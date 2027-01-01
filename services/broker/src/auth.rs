//! Who's calling. Every endpoint except `/health` and `/health/db` needs
//! `Authorization: Bearer <token>`, and the token says which app is calling. Each web app
//! has its own token and may call only the routes it needs (`Caller::permits`):
//!
//! | Token                     | Caller            | May                                                                 |
//! |---------------------------|-------------------|---------------------------------------------------------------------|
//! | `INSTRUCTION_TOKEN`       | instruction apps  | instructions, quotes, bills and billers; read accounts              |
//! | `ACCOUNT_TOKEN`           | Account Management| the Bank's own accounts, products, days, notices, statements, `/summary` |
//! | `EXTERNAL_ACCOUNT_TOKEN`  | External accounts | external accounts, and `GET /v1/accounts?family=external`           |
//! | `MONEY_TOKEN`             | Money             | `/summary`, `/audit`, the ledger views (read only)                  |
//! | `SETTLEMENT_TOKEN`        | Settlement        | `/settlement/...`, read instructions, record bank results           |
//!
//! `GET /status` accepts any of them. A token for the wrong app is 403.
//!
//! So a bank result can only come from the Settlement app, and a compromised web app
//! can't call the others' routes. Nothing that can reach the Broker can create, cancel
//! or settle anything without a token.
//!
//! A change also needs the person signed in to the component that sent it, for the audit
//! log (see `audit.rs`). The components send Identity's token for them
//! (`X-Identity-Token`, checked with `IDENTITY_PUBLIC_KEY`): the name comes from the
//! token, so a component can't act for anyone but who is signed in to it, and Identity has
//! already checked they're active. Nothing else names a person: the Broker keeps no users
//! of its own, and the old `X-Acting-User` header is refused (400).
//!
//! The token also carries the person's role, which decides what they see ([`Scope`]): an
//! admin sees and may act on everything; a user only their own accounts, and the
//! instructions they submitted or that touch their accounts. A web app must name a person
//! for every account and instruction call, reads included. The Settlement app works for
//! the Bank as a whole and sees everything.

use std::sync::Arc;

use axum::{
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use common::{identity_token, server::bearer_token, users::Role};

use crate::{AppState, Keys, error::AppError};

/// The header the components sent before identity tokens: refused now, so a component
/// still sending it is noticed rather than its changes going unattributed.
const OLD_ACTING_USER_HEADER: &str = "x-acting-user";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    /// Funds Transfer, Disbursements and Bill Payment, with `INSTRUCTION_TOKEN`.
    Instruction,
    /// Account Management, with `ACCOUNT_TOKEN`.
    Account,
    /// External accounts, with `EXTERNAL_ACCOUNT_TOKEN`.
    ExternalAccount,
    /// Money, with `MONEY_TOKEN`.
    Money,
    /// The Settlement app, with `SETTLEMENT_TOKEN`.
    Settlement,
}

impl Caller {
    /// Who holds `token`, if anyone.
    fn from_token(keys: &Keys, token: &str) -> Option<Self> {
        let given = token.as_bytes();
        // Check every token, always, so the time taken doesn't say which one it nearly was.
        let instruction = keys.instruction_token.accepts(given);
        let account = keys.account_token.accepts(given);
        let external = keys.external_account_token.accepts(given);
        let money = keys.money_token.accepts(given);
        let settlement = keys.settlement_token.accepts(given);
        // Start-up refuses overlapping tokens, so at most one of these is true.
        if instruction {
            Some(Self::Instruction)
        } else if account {
            Some(Self::Account)
        } else if external {
            Some(Self::ExternalAccount)
        } else if money {
            Some(Self::Money)
        } else if settlement {
            Some(Self::Settlement)
        } else {
            None
        }
    }

    /// How the audit log names this caller.
    pub fn via(self) -> &'static str {
        match self {
            Self::Instruction => "instruction",
            Self::Account => "account",
            Self::ExternalAccount => "external-account",
            Self::Money => "money",
            Self::Settlement => "settlement",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Instruction => "the instruction apps",
            Self::Account => "Account Management",
            Self::ExternalAccount => "External accounts",
            Self::Money => "Money",
            Self::Settlement => "the Settlement app",
        }
    }

    /// Whether this caller may use `method` on `path` (query matters for `GET /v1/accounts`).
    /// Unknown paths are refused. A new route has to be added here or no token can call it.
    pub fn permits(self, method: &str, path: &str, query: Option<&str>) -> bool {
        let Some(segs) = segments(path) else {
            return false;
        };
        if method == "GET" && segs.as_slice() == ["status"] {
            return true;
        }
        match self {
            Self::Instruction => instruction_may(method, &segs),
            Self::Account => account_may(method, &segs, query),
            Self::ExternalAccount => external_may(method, &segs, query),
            Self::Money => money_may(method, &segs),
            Self::Settlement => settlement_may(method, &segs),
        }
    }

    /// 403 unless the caller is `wanted`; `what` finishes "only ... may ...".
    pub fn require(self, wanted: Caller, what: &str) -> Result<(), AppError> {
        if self == wanted {
            Ok(())
        } else {
            tracing::warn!(caller = ?self, "refused: only {} may {what}", wanted.name());
            Err(AppError::Forbidden(format!(
                "only {} may {what}",
                wanted.name()
            )))
        }
    }

    /// 403 for a route this caller may not use. Settlement-only routes keep the wording
    /// the Settlement checks look for.
    fn refused(self, method: &str, path: &str, query: Option<&str>) -> AppError {
        let settlement_only = Caller::Settlement.permits(method, path, query)
            && !Caller::Instruction.permits(method, path, query)
            && !Caller::Account.permits(method, path, query)
            && !Caller::ExternalAccount.permits(method, path, query)
            && !Caller::Money.permits(method, path, query);
        if settlement_only {
            tracing::warn!(caller = ?self, path, "refused: only the Settlement app may use this endpoint");
            return AppError::Forbidden("only the Settlement app may use this endpoint".into());
        }
        tracing::warn!(caller = ?self, path, "refused: this caller may not use this endpoint");
        AppError::Forbidden("this caller may not use this endpoint".into())
    }
}

/// `/v1/payments`, `/v1/transfers`, `/v1/disbursements`, `/v1/bill-payments`, `/v1/instructions`.
fn instruction_collection(name: &str) -> bool {
    matches!(
        name,
        "payments" | "transfers" | "disbursements" | "bill-payments" | "instructions"
    )
}

fn instruction_may(method: &str, segs: &[&str]) -> bool {
    match segs {
        ["v1", col] if instruction_collection(col) => true,
        ["v1", col, _] if instruction_collection(col) && method == "GET" => true,
        ["v1", col, _, action]
            if instruction_collection(col)
                && method == "POST"
                && matches!(*action, "cancel" | "change") =>
        {
            true
        }
        ["v1", "transactions"] | ["v1", "transactions", _] if method == "GET" => true,
        ["v1", "fx", "quotes"] if method == "POST" => true,
        ["v1", "accounts"] if method == "GET" => true,
        ["v1", "bank-accounts"] | ["v1", "bank-accounts", _] if method == "GET" => true,
        ["v1", "external-accounts"] | ["v1", "external-accounts", _] if method == "GET" => true,
        ["v1", "billing-accounts"]
        | ["v1", "billing-accounts", _]
        | ["v1", "billing-accounts", _, "owner"] => true,
        ["v1", "billers"] | ["v1", "billers", _] => true,
        ["v1", "billers", _, "merge"] if method == "POST" => true,
        _ => false,
    }
}

fn account_may(method: &str, segs: &[&str], query: Option<&str>) -> bool {
    match segs {
        ["v1", "accounts"] if method == "GET" && family_is(query, "bank") => true,
        ["v1", "bank-accounts", ..] => true,
        ["v1", "deposit-products"] | ["v1", "deposit-products", _] => true,
        ["v1", "deposit-products", _, "versions"] if method == "POST" => true,
        ["v1", "deposit-days"] if method == "GET" => true,
        ["v1", "deposit-days", "close"] if method == "POST" => true,
        ["v1", "notices"] | ["v1", "notices", "unread"] if method == "GET" => true,
        ["v1", "notices", "read"] if method == "POST" => true,
        ["summary"] if method == "GET" => true,
        _ => false,
    }
}

fn external_may(method: &str, segs: &[&str], query: Option<&str>) -> bool {
    match segs {
        ["v1", "accounts"] if method == "GET" && family_is(query, "external") => true,
        ["v1", "external-accounts", ..] => true,
        _ => false,
    }
}

fn money_may(method: &str, segs: &[&str]) -> bool {
    if method != "GET" {
        return false;
    }
    matches!(
        segs,
        ["summary"]
            | ["audit"]
            | ["v1", "ledger", "trial-balance"]
            | ["v1", "ledger", "lines"]
            | ["v1", "ledger", "customers"]
    )
}

fn settlement_may(method: &str, segs: &[&str]) -> bool {
    if segs.first() == Some(&"settlement") {
        return true;
    }
    match segs {
        ["v1", "transactions"] | ["v1", "transactions", _] if method == "GET" => true,
        ["v1", "transactions", _, "result"] if method == "POST" => true,
        _ => false,
    }
}

/// `family` is present once and is exactly `want` (no other family, and not omitted).
fn family_is(query: Option<&str>, want: &str) -> bool {
    let Some(query) = query else {
        return false;
    };
    let mut found = false;
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if key == "family" {
            if found || value != want {
                return false;
            }
            found = true;
        }
    }
    found
}

/// Path segments, or None for an empty, relative, or `//` path. Fail closed.
fn segments(path: &str) -> Option<Vec<&str>> {
    if !path.starts_with('/') || path.contains("//") {
        return None;
    }
    let segs: Vec<&str> = path.split('/').skip(1).collect();
    if segs.iter().any(|s| s.is_empty()) {
        return None;
    }
    Some(segs)
}

/// Who is behind a request: the caller (from its token) and the person signed in to it
/// (from Identity's token), or a service acting for no one in particular.
#[derive(Debug, Clone)]
pub struct Actor {
    pub caller: Caller,
    user: Option<Arc<str>>,
    /// The person's role, from Identity's token (None for a service).
    role: Option<Role>,
}

/// What a request may see and act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// Everything: an admin, or the Settlement app.
    All,
    /// Only what belongs to this person: their own accounts, and the instructions they
    /// submitted or that touch their accounts.
    Own(Arc<str>),
}

impl Scope {
    /// The person to filter by, as a bound SQL parameter: NULL means everything.
    pub fn owner(&self) -> Option<&str> {
        match self {
            Self::All => None,
            Self::Own(user) => Some(user),
        }
    }
}

impl Actor {
    /// A service acting on its own, for no one in particular (the Settlement app
    /// re-sealing account numbers, or recording the correspondent's results). Logged
    /// under `name`.
    pub fn service(caller: Caller, name: &str) -> Self {
        Self {
            caller,
            user: Some(name.into()),
            role: None,
        }
    }

    /// Whether the person is an admin.
    pub fn is_admin(&self) -> bool {
        self.role == Some(Role::Admin)
    }

    /// What this request may see: the Settlement app and admins everything, a user their
    /// own. A web app must name the person (400 without one), even to read.
    pub fn scope(&self) -> Result<Scope, AppError> {
        match self.caller {
            Caller::Settlement => Ok(Scope::All),
            Caller::Instruction | Caller::Account | Caller::ExternalAccount | Caller::Money => {
                let user = self.user()?;
                Ok(if self.is_admin() {
                    Scope::All
                } else {
                    Scope::Own(user.into())
                })
            }
        }
    }

    /// 403 unless the person is an admin; `what` finishes "only admins may ...".
    pub fn require_admin(&self, what: &str) -> Result<(), AppError> {
        self.user()?;
        if self.is_admin() {
            Ok(())
        } else {
            tracing::warn!("refused: only admins may {what}");
            Err(AppError::Forbidden(format!("only admins may {what}")))
        }
    }

    /// Whether the call named a person.
    pub fn is_named(&self) -> bool {
        self.user.is_some()
    }

    /// The person, which every change needs (400 without one).
    pub fn user(&self) -> Result<&str, AppError> {
        self.user.as_deref().ok_or_else(|| {
            AppError::BadRequest(format!(
                "a change needs the signed-in person's identity token ({})",
                identity_token::HEADER
            ))
        })
    }
}

/// A known token, and only a route that token may call ([`Caller::permits`]).
async fn authorize(
    State(s): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    let caller = identify(&s.keys, &request)?;
    let method = request.method().as_str();
    let path = request.uri().path();
    let query = request.uri().query();
    if !caller.permits(method, path, query) {
        return Err(caller.refused(method, path, query));
    }
    with_actor(&s.keys, caller, request, next).await
}

/// Any known caller, limited to the routes its token may call.
pub async fn any_caller(
    state: State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    authorize(state, request, next).await
}

/// A web app's token, limited to the routes that app may call. Settlement-only routes
/// are refused here too: the allow-list is what decides.
pub async fn apps_only(
    state: State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    authorize(state, request, next).await
}

/// The Settlement app's token, limited to its routes. Another app's token is refused.
pub async fn settlement_only(
    state: State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    authorize(state, request, next).await
}

async fn with_actor(
    keys: &Keys,
    caller: Caller,
    mut request: Request,
    next: Next,
) -> Result<Response, AppError> {
    if request.headers().contains_key(OLD_ACTING_USER_HEADER) {
        tracing::warn!(path = %request.uri().path(), "refused: X-Acting-User sent");
        return Err(AppError::BadRequest(format!(
            "X-Acting-User is no longer accepted: send the signed-in person's identity token ({})",
            identity_token::HEADER
        )));
    }
    // Only Identity's word names a person.
    let (user, role) = match request.headers().get(identity_token::HEADER) {
        None => (None, None),
        Some(token) => {
            let who = token
                .to_str()
                .map_err(|_| "not text".to_string())
                .and_then(|t| keys.identity.verify(t))
                .map_err(|e| {
                    tracing::warn!(path = %request.uri().path(), "identity token refused: {e}");
                    AppError::Unauthorized
                })?;
            (Some(Arc::from(who.user.as_str())), Some(who.role))
        }
    };
    let actor = Actor { caller, user, role };
    request.extensions_mut().insert(caller);
    let span = tracing::info_span!("actor", user = actor.user.as_deref().unwrap_or("-"));
    request.extensions_mut().insert(actor);
    use tracing::Instrument;
    Ok(next.run(request).instrument(span).await)
}

fn identify(keys: &Keys, request: &Request) -> Result<Caller, AppError> {
    Caller::from_token(keys, bearer_token(request.headers())).ok_or_else(|| {
        tracing::warn!(path = %request.uri().path(), "request without a valid token");
        AppError::Unauthorized
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::shared_token::SharedToken;

    fn keys() -> Keys {
        let g = sealing::generate_keys();
        Keys {
            sealing: sealing::SealingKey::from_base64(&g.seal_public_key).unwrap(),
            fingerprints: sealing::Fingerprinter::from_base64(&g.fingerprint_key).unwrap(),
            fingerprint_lost: None,
            binder: sealing::Binder::from_base64(&g.binding_key).unwrap(),
            settlement_token: SharedToken::new("SETTLEMENT_TOKEN", &"s".repeat(40), None).unwrap(),
            instruction_token: SharedToken::new(
                "INSTRUCTION_TOKEN",
                &"i".repeat(40),
                Some(&"j".repeat(40)),
            )
            .unwrap(),
            account_token: SharedToken::new("ACCOUNT_TOKEN", &"a".repeat(40), None).unwrap(),
            external_account_token: SharedToken::new(
                "EXTERNAL_ACCOUNT_TOKEN",
                &"e".repeat(40),
                None,
            )
            .unwrap(),
            money_token: SharedToken::new("MONEY_TOKEN", &"m".repeat(40), None).unwrap(),
            identity: identity_token::Verifier::from_base64(
                &identity_token::generate_keys().unwrap().1,
                identity_token::BROKER,
            )
            .unwrap(),
        }
    }

    #[test]
    fn tokens_identify_callers() {
        let k = keys();
        assert_eq!(
            Caller::from_token(&k, &"i".repeat(40)),
            Some(Caller::Instruction)
        );
        assert_eq!(
            Caller::from_token(&k, &"a".repeat(40)),
            Some(Caller::Account)
        );
        assert_eq!(
            Caller::from_token(&k, &"e".repeat(40)),
            Some(Caller::ExternalAccount)
        );
        assert_eq!(Caller::from_token(&k, &"m".repeat(40)), Some(Caller::Money));
        assert_eq!(
            Caller::from_token(&k, &"s".repeat(40)),
            Some(Caller::Settlement)
        );
        assert_eq!(
            Caller::from_token(&k, &"j".repeat(40)),
            Some(Caller::Instruction),
            "the token INSTRUCTION_TOKEN replaces, during a change"
        );
        assert_eq!(Caller::from_token(&k, &"u".repeat(40)), None);
        assert_eq!(Caller::from_token(&k, &"i".repeat(39)), None);
        assert_eq!(Caller::from_token(&k, ""), None);
    }

    #[test]
    fn changes_need_a_person() {
        let nobody = Actor {
            caller: Caller::Instruction,
            user: None,
            role: None,
        };
        assert!(matches!(nobody.user(), Err(AppError::BadRequest(_))));
        assert!(matches!(nobody.scope(), Err(AppError::BadRequest(_))));
        let alice = Actor {
            caller: Caller::Account,
            user: Some("alice".into()),
            role: Some(Role::User),
        };
        assert!(matches!(alice.user(), Ok("alice")));
    }

    #[test]
    fn scopes() {
        let person = |role| Actor {
            caller: Caller::Money,
            user: Some("alice".into()),
            role: Some(role),
        };
        assert!(matches!(person(Role::User).scope(), Ok(Scope::Own(u)) if &*u == "alice"));
        assert!(matches!(person(Role::Admin).scope(), Ok(Scope::All)));
        assert!(person(Role::Admin).require_admin("x").is_ok());
        assert!(matches!(
            person(Role::User).require_admin("x"),
            Err(AppError::Forbidden(_))
        ));
        let settlement = Actor {
            caller: Caller::Settlement,
            user: None,
            role: None,
        };
        assert!(matches!(settlement.scope(), Ok(Scope::All)));
    }

    #[test]
    fn require() {
        assert!(Caller::Account.require(Caller::Account, "x").is_ok());
        assert!(matches!(
            Caller::Instruction.require(Caller::Settlement, "x"),
            Err(AppError::Forbidden(_))
        ));
    }

    #[test]
    fn each_caller_keeps_to_its_routes() {
        let ok = |c: Caller, method: &str, path: &str| {
            let (path, query) = match path.split_once('?') {
                Some((path, query)) => (path, Some(query)),
                None => (path, None),
            };
            assert!(
                c.permits(method, path, query),
                "{c:?} should be allowed {method} {path}"
            );
        };
        let no = |c: Caller, method: &str, path: &str| {
            let (path, query) = match path.split_once('?') {
                Some((path, query)) => (path, Some(query)),
                None => (path, None),
            };
            assert!(
                !c.permits(method, path, query),
                "{c:?} should be refused {method} {path}"
            );
        };

        let instruction = Caller::Instruction;
        ok(instruction, "POST", "/v1/payments");
        ok(instruction, "GET", "/v1/instructions/4");
        ok(instruction, "POST", "/v1/transfers/4/cancel");
        ok(instruction, "POST", "/v1/payments/4/change");
        ok(instruction, "GET", "/v1/transactions");
        ok(instruction, "GET", "/v1/transactions/9");
        no(instruction, "POST", "/v1/transactions/9/result");
        ok(instruction, "POST", "/v1/fx/quotes");
        ok(instruction, "GET", "/v1/accounts");
        ok(instruction, "GET", "/v1/accounts?family=bank,external");
        ok(instruction, "GET", "/v1/bank-accounts");
        ok(instruction, "GET", "/v1/bank-accounts/3");
        ok(instruction, "GET", "/v1/external-accounts/3");
        no(instruction, "POST", "/v1/bank-accounts");
        no(instruction, "GET", "/v1/bank-accounts/3/ledger");
        no(instruction, "POST", "/v1/external-accounts");
        ok(instruction, "POST", "/v1/billing-accounts");
        ok(instruction, "PUT", "/v1/billing-accounts/2/owner");
        ok(instruction, "POST", "/v1/billers/2/merge");
        no(instruction, "GET", "/summary");
        no(instruction, "GET", "/audit");
        no(instruction, "GET", "/settlement");
        ok(instruction, "GET", "/status");

        let account = Caller::Account;
        ok(account, "GET", "/v1/accounts?family=bank");
        ok(account, "GET", "/v1/accounts?status=active&family=bank");
        no(account, "GET", "/v1/accounts");
        no(account, "GET", "/v1/accounts?family=external");
        no(account, "GET", "/v1/accounts?family=bank,external");
        no(account, "GET", "/v1/accounts?family=bank&family=bank");
        ok(account, "POST", "/v1/bank-accounts");
        ok(account, "POST", "/v1/bank-accounts/3/deposits");
        ok(account, "GET", "/v1/bank-accounts/3/ledger");
        ok(account, "PUT", "/v1/bank-accounts/3/product");
        ok(account, "GET", "/v1/bank-accounts/3/statements");
        ok(account, "POST", "/v1/bank-accounts/3/reactivate");
        ok(account, "GET", "/v1/deposit-products/1");
        ok(account, "POST", "/v1/deposit-days/close");
        ok(account, "POST", "/v1/notices/read");
        ok(account, "GET", "/summary");
        ok(account, "GET", "/status");
        no(account, "POST", "/v1/payments");
        no(account, "POST", "/v1/external-accounts");
        no(account, "GET", "/audit");
        no(account, "GET", "/v1/ledger/lines");
        no(account, "GET", "/settlement");

        let external = Caller::ExternalAccount;
        ok(external, "GET", "/v1/accounts?family=external");
        no(external, "GET", "/v1/accounts");
        no(external, "GET", "/v1/accounts?family=bank");
        ok(external, "POST", "/v1/external-accounts");
        ok(external, "PATCH", "/v1/external-accounts/4");
        ok(external, "GET", "/status");
        no(external, "POST", "/v1/bank-accounts");
        no(external, "GET", "/v1/bank-accounts");
        no(external, "POST", "/v1/payments");
        no(external, "GET", "/audit");
        no(external, "GET", "/summary");

        let money = Caller::Money;
        ok(money, "GET", "/summary");
        ok(money, "GET", "/audit");
        ok(money, "GET", "/v1/ledger/trial-balance");
        ok(money, "GET", "/v1/ledger/lines");
        ok(money, "GET", "/v1/ledger/customers");
        ok(money, "GET", "/status");
        no(money, "POST", "/summary");
        no(money, "POST", "/v1/payments");
        no(money, "POST", "/v1/bank-accounts");
        no(money, "GET", "/v1/accounts");
        no(money, "GET", "/settlement");

        let settlement = Caller::Settlement;
        ok(settlement, "GET", "/settlement");
        ok(settlement, "POST", "/settlement/batches");
        ok(settlement, "GET", "/v1/transactions");
        ok(settlement, "GET", "/v1/transactions/9");
        ok(settlement, "POST", "/v1/transactions/9/result");
        ok(settlement, "GET", "/status");
        no(settlement, "POST", "/v1/payments");
        no(settlement, "GET", "/v1/payments");
        no(settlement, "POST", "/v1/bank-accounts");
        no(settlement, "GET", "/summary");
        no(settlement, "GET", "/audit");

        for caller in [
            Caller::Instruction,
            Caller::Account,
            Caller::ExternalAccount,
            Caller::Money,
            Caller::Settlement,
        ] {
            no(caller, "GET", "/v1/no-such");
            no(caller, "GET", "//v1/payments");
            no(caller, "GET", "/");
        }
    }

    #[test]
    fn settlement_only_routes_name_the_settlement_app() {
        let err = Caller::Instruction
            .refused("GET", "/settlement", None)
            .to_string();
        assert!(err.contains("Settlement app"), "{err}");
        let err = Caller::Account
            .refused("POST", "/v1/payments", None)
            .to_string();
        assert!(!err.contains("Settlement app"), "{err}");
    }
}
