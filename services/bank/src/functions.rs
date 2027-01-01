//! The function list: which component owns which path on the Bank.
//!
//! A TOML file (`FUNCTIONS_FILE`), one `[[function]]` per component:
//!
//! ```toml
//! [[function]]
//! name = "Money"
//! prefix = "/money"                    # every path under it goes to this component
//! url = "https://money-app:3000"       # where it is; the path is passed on unchanged
//! health = "/health"                   # on `url`, for the home page (default /health)
//! summary = "/money/summary.json"      # optional: headline numbers for its card
//! role = "user"                        # who sees its card: "user" (everyone) or "admin"
//! card = true                          # a card on the home page, in the file's order (false: none)
//! slug = "money"                       # colour theme
//! description = "Payments, transfers and settlement."
//! links = [{ label = "Payments", href = "/money/payments" }]
//! old_hosts = ["money.localhost"]      # where it used to be: sent here (see PUBLIC_URL)
//! old_prefixes = ["/money/payments"]   # paths it had before: a GET for one comes to its home
//! ```
//!
//! And the React frontend (`frontend/`, served by nginx), which draws every page (the
//! components only answer their JSON APIs; sign-in is Identity's own page):
//!
//! ```toml
//! [web]
//! url = "https://frontend:8443"        # nginx: /index.html is the page shell, /assets/… its files
//! pages = ["/money/activity"]          # exact paths the frontend draws
//! ```
//!
//! A GET for one of `pages` is answered with the shell (after the session check, like
//! every page); anything else under a function's prefix (its API) goes to the function.
//! `/assets/…` goes to nginx (in Kubernetes Traefik sends it there first, so only Compose
//! reaches the Bank with it).
//!
//! A request goes to the function with the longest prefix that matches it whole
//! (`/money/payments/x` → `/money/payments`, not `/money`), in one hop. Adding a function
//! (Loans, say) is a new entry here; the Bank's code doesn't change.

use std::path::Path;

use common::users::Role;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    function: Vec<Function>,
    web: Option<Web>,
}

/// The React frontend: nginx serving the built files, and the pages it draws.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Web {
    /// Where nginx is: `{url}/index.html` is the page shell, `{url}/assets/…` its files.
    pub url: String,
    /// The pages the frontend draws, as exact paths.
    #[serde(default)]
    pub pages: Vec<String>,
}

/// Where the frontend's built files are, on the Bank and on nginx.
pub const ASSETS: &str = "/assets/";

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Function {
    pub name: String,
    pub prefix: String,
    pub url: String,
    #[serde(default = "default_health")]
    pub health: String,
    pub summary: Option<String>,
    #[serde(default = "default_role", deserialize_with = "role")]
    pub role: Role,
    #[serde(default = "yes")]
    pub card: bool,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub links: Vec<Link>,
    /// Host names it had before the Bank: a request for one goes to its path here.
    #[serde(default)]
    pub old_hosts: Vec<String>,
    /// Paths it had before (the apps it replaced): a GET for one, or anything under it,
    /// goes to this function's home page. The paths under them were different.
    #[serde(default)]
    pub old_prefixes: Vec<String>,
    /// May its answers set cookies? Only Identity's, which owns the session: the Bank
    /// drops `Set-Cookie` from every other function, so no other component can
    /// overwrite or plant the session cookie.
    #[serde(default)]
    pub sets_cookies: bool,
    /// Where it stands in the file: home-page cards keep that order.
    #[serde(skip)]
    pub position: usize,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Link {
    pub label: String,
    pub href: String,
}

fn default_health() -> String {
    "/health".into()
}
fn default_role() -> Role {
    Role::User
}
fn yes() -> bool {
    true
}
fn role<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Role, D::Error> {
    let s = String::deserialize(d)?;
    Role::parse(&s)
        .ok_or_else(|| serde::de::Error::custom(format!("role must be user or admin, not {s:?}")))
}

/// Every function, checked.
#[derive(Debug, Clone)]
pub struct Functions {
    all: Vec<Function>,
    web: Option<Web>,
}

impl Functions {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| anyhow::anyhow!("can't read FUNCTIONS_FILE {}: {e}", path.display()))?;
        Self::parse(&text).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))
    }

    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let file: File = toml::from_str(text)?;
        let mut all = file.function;
        let mut web = file.web;
        for (i, f) in all.iter_mut().enumerate() {
            f.position = i;
            f.url = f.url.trim_end_matches('/').to_string();
            let p = &f.prefix;
            let ok = p.len() > 1
                && p.starts_with('/')
                && !p.ends_with('/')
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/-_".contains(&b))
                && !p.contains("//");
            if !ok {
                anyhow::bail!(
                    "{}: prefix {p:?} must look like /name or /name/part (not / itself)",
                    f.name
                );
            }
            if !(f.url.starts_with("http://") || f.url.starts_with("https://")) {
                anyhow::bail!("{}: url {:?} must be http:// or https://", f.name, f.url);
            }
            for path in std::iter::once(&f.health).chain(f.summary.iter()) {
                if !path.starts_with('/') {
                    anyhow::bail!("{}: {path:?} must be a path starting with /", f.name);
                }
            }
            if f.slug.is_empty() {
                f.slug = p.rsplit('/').next().unwrap_or_default().to_string();
            }
        }
        for (i, f) in all.iter().enumerate() {
            if all[..i].iter().any(|g| g.prefix == f.prefix) {
                anyhow::bail!("two functions claim {}", f.prefix);
            }
        }
        if let Some(w) = &mut web {
            w.url = w.url.trim_end_matches('/').to_string();
            if !(w.url.starts_with("http://") || w.url.starts_with("https://")) {
                anyhow::bail!("web: url {:?} must be http:// or https://", w.url);
            }
            for page in &w.pages {
                // `/` too: the home page.
                let ok = plain_path(page)
                    && (page == "/" || !page.ends_with('/'))
                    && !page.contains(['?', '#'])
                    && !page.starts_with(ASSETS)
                    // A `:name` is a whole segment, with a name.
                    && page.split('/').all(|seg| {
                        !seg.contains(':') || (seg.len() > 1 && seg.rfind(':') == Some(0))
                    });
                if !ok {
                    anyhow::bail!(
                        "web: page {page:?} must be a plain path like /money/activity (not under {ASSETS})"
                    );
                }
            }
        }
        let urls = || all.iter().map(|f| &f.url).chain(web.iter().map(|w| &w.url));
        if urls().any(|u| u.starts_with("https://")) && urls().any(|u| u.starts_with("http://")) {
            anyhow::bail!("the functions' and web's urls must all be https://, or all http://");
        }
        // Longest prefix first, so the first match is the right one.
        all.sort_by_key(|f| std::cmp::Reverse(f.prefix.len()));
        Ok(Self { all, web })
    }

    /// Who owns `path`: the longest prefix it matches whole.
    pub fn owner(&self, path: &str) -> Option<&Function> {
        self.all.iter().find(|f| {
            path == f.prefix
                || path
                    .strip_prefix(f.prefix.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    }

    /// The function `path` moved to: it's under one of that function's old prefixes,
    /// and no function owns a prefix as long that covers it (`/money` doesn't count
    /// against `/money/payments`; a function at `/money/payments` itself would).
    pub fn renamed_from(&self, path: &str) -> Option<&Function> {
        let under = |prefix: &str| {
            path == prefix
                || path
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('/'))
        };
        let (f, old) = self.all.iter().find_map(|f| {
            f.old_prefixes
                .iter()
                .find(|o| under(o))
                .map(|o| (f, o.len()))
        })?;
        let owned = self.owner(path).is_some_and(|o| o.prefix.len() >= old);
        (!owned).then_some(f)
    }

    /// The function that used to live at `host` (without its port), if any.
    pub fn moved_from(&self, host: &str) -> Option<&Function> {
        let host = host.rsplit_once(':').map_or(host, |(h, _)| h);
        self.all
            .iter()
            .find(|f| f.old_hosts.iter().any(|o| o.eq_ignore_ascii_case(host)))
    }

    pub fn all(&self) -> &[Function] {
        &self.all
    }

    /// The React frontend, if there is one.
    pub fn web(&self) -> Option<&Web> {
        self.web.as_ref()
    }

    /// Whether the frontend draws `path` (exact match).
    pub fn drawn_by_web(&self, path: &str) -> bool {
        self.web
            .as_ref()
            .is_some_and(|w| w.pages.iter().any(|p| page_matches(p, path)))
    }

    /// The home page's cards `role` may see, in the file's order.
    pub fn cards(&self, role: Role) -> Vec<&Function> {
        let mut cards: Vec<_> = self
            .all
            .iter()
            .filter(|f| f.card && (f.role == Role::User || role == Role::Admin))
            .collect();
        cards.sort_by_key(|f| f.position);
        cards
    }

    /// Whether the components are reached over https.
    pub fn https(&self) -> bool {
        self.all
            .iter()
            .map(|f| &f.url)
            .chain(self.web.iter().map(|w| &w.url))
            .any(|u| u.starts_with("https://"))
    }
}

/// Whether `path` is the page `pattern` names: the same segments, where a `:name`
/// segment stands for any one (non-empty) segment, as in React Router.
/// `/accounts/accounts/:id` is `/accounts/accounts/12`, not `/accounts/accounts/12/x`.
fn page_matches(pattern: &str, path: &str) -> bool {
    let (mut p, mut q) = (pattern.split('/'), path.split('/'));
    loop {
        match (p.next(), q.next()) {
            (None, None) => return true,
            (Some(a), Some(b)) if a.starts_with(':') => {
                if b.is_empty() {
                    return false;
                }
            }
            (Some(a), Some(b)) if a == b => {}
            _ => return false,
        }
    }
}

/// Whether a path is plain enough to route: no `..` or `.` segments, no `//`, no
/// backslashes, and no percent-encoded dots, slashes or backslashes, which a component
/// might decode into something that isn't under its prefix.
pub fn plain_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    path.starts_with('/')
        && !path.contains("//")
        && !path.contains('\\')
        && !["%2e", "%2f", "%5c", "%00"]
            .iter()
            .any(|e| lower.contains(e))
        && !path.split('/').any(|seg| seg == "." || seg == "..")
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = r#"
[[function]]
name = "Money"
prefix = "/money"
url = "http://money-app:3000/"
summary = "/money/summary.json"

[[function]]
name = "Payments"
prefix = "/money/payments"
url = "http://payment-app:3000"
card = false
old_hosts = ["payments.localhost"]

[[function]]
name = "Identity"
prefix = "/identity"
url = "http://identity:3000"

[[function]]
name = "Loans"
prefix = "/loans"
url = "http://loans:3000"
role = "admin"
"#;

    #[test]
    fn old_paths_go_to_the_app_that_replaced_them() {
        let f = Functions::parse(
            r#"
[[function]]
name = "Money"
prefix = "/money"
url = "http://money-app:3000"

[[function]]
name = "Funds Transfer"
prefix = "/money/transfers"
url = "http://instruction-app:3000"
old_prefixes = ["/money/payments", "/money/instructions"]

[[function]]
name = "Bill payments"
prefix = "/money/bill-payments"
url = "http://instruction-app:3000"
"#,
        )
        .unwrap();
        let moved = |p| f.renamed_from(p).map(|f| f.prefix.as_str());
        assert_eq!(moved("/money/payments"), Some("/money/transfers"));
        assert_eq!(
            moved("/money/instructions/instructions/3/status"),
            Some("/money/transfers")
        );
        assert_eq!(moved("/money/transfers/transfers"), None);
        assert_eq!(moved("/money/paymentsx"), None);
        assert_eq!(moved("/money/bill-payments"), None);
        assert_eq!(moved("/money"), None);
        let still = Functions::parse(
            r#"
[[function]]
name = "Payments"
prefix = "/money/payments"
url = "http://payment-app:3000"

[[function]]
name = "Instructions"
prefix = "/money/instructions"
url = "http://instruction-app:3000"
old_prefixes = ["/money/payments"]
"#,
        )
        .unwrap();
        assert_eq!(
            still
                .renamed_from("/money/payments")
                .map(|f| f.name.as_str()),
            None,
            "while the old app is still listed, it keeps its path"
        );
    }

    #[test]
    fn longest_prefix_wins() {
        let f = Functions::parse(LIST).unwrap();
        let owner = |p| f.owner(p).map(|f| f.name.as_str());
        assert_eq!(owner("/money"), Some("Money"));
        assert_eq!(owner("/money/activity"), Some("Money"));
        assert_eq!(owner("/money/payments"), Some("Payments"));
        assert_eq!(owner("/money/payments/payments/3/status"), Some("Payments"));
        assert_eq!(owner("/money/paymentsx"), Some("Money"));
        assert_eq!(owner("/moneyx"), None);
        assert_eq!(owner("/"), None);
        assert_eq!(owner("/identity/sign-in"), Some("Identity"));
        assert_eq!(f.owner("/money").unwrap().url, "http://money-app:3000");
        assert_eq!(f.owner("/money").unwrap().slug, "money");
        assert_eq!(
            f.moved_from("Payments.localhost:443")
                .map(|f| f.prefix.as_str()),
            Some("/money/payments")
        );
        assert!(f.moved_from("bank.localhost").is_none());
    }

    #[test]
    fn cards_by_role() {
        let f = Functions::parse(LIST).unwrap();
        let names = |r| {
            f.cards(r)
                .iter()
                .map(|f| f.name.clone())
                .collect::<Vec<_>>()
        };
        // In the file's order.
        assert_eq!(names(Role::User), ["Money", "Identity"]);
        assert_eq!(names(Role::Admin), ["Money", "Identity", "Loans"]);
    }

    #[test]
    fn refuses_bad_lists() {
        let one = |prefix: &str, url: &str| {
            format!("[[function]]\nname = \"X\"\nprefix = \"{prefix}\"\nurl = \"{url}\"\n")
        };
        assert!(Functions::parse(&one("/", "http://x")).is_err());
        assert!(Functions::parse(&one("/x/", "http://x")).is_err());
        assert!(Functions::parse(&one("x", "http://x")).is_err());
        assert!(Functions::parse(&one("/x", "ftp://x")).is_err());
        assert!(
            Functions::parse(&format!(
                "{}{}",
                one("/x", "http://a"),
                one("/x", "http://b")
            ))
            .is_err()
        );
        assert!(
            Functions::parse(&format!(
                "{}{}",
                one("/x", "http://a"),
                one("/y", "https://b")
            ))
            .is_err()
        );
        assert!(
            Functions::parse(
                "[[function]]\nname = \"X\"\nprefix = \"/x\"\nurl = \"http://x\"\nrole = \"boss\"\n"
            )
            .is_err()
        );
        assert!(
            Functions::parse(
                "[[function]]\nname = \"X\"\nprefix = \"/x\"\nurl = \"http://x\"\nsurprise = 1\n"
            )
            .is_err()
        );
    }

    #[test]
    fn the_shipped_lists_parse() {
        for text in [
            include_str!("../../../k8s/bank/functions.toml"),
            include_str!("../functions.compose.toml"),
        ] {
            let f = Functions::parse(text).unwrap();
            assert_eq!(
                f.owner("/money/transfers/x").unwrap().name,
                "Funds Transfer"
            );
            for old in ["/money/payments/x", "/money/instructions"] {
                assert_eq!(f.renamed_from(old).unwrap().name, "Funds Transfer");
            }
            assert_eq!(
                f.moved_from("transfers.localhost").unwrap().prefix,
                "/money/transfers"
            );
            assert_eq!(f.moved_from("users.localhost").unwrap().prefix, "/identity");
            // Only Identity, which owns the session, may set cookies.
            let setters: Vec<&str> = f
                .all
                .iter()
                .filter(|f| f.sets_cookies)
                .map(|f| f.name.as_str())
                .collect();
            assert_eq!(setters, ["Identity"]);
            assert!(f.https(), "the shipped function lists are https");
            assert!(f.drawn_by_web("/"));
            assert!(f.drawn_by_web("/web-check"));
            assert!(f.drawn_by_web("/money/activity"));
            assert!(f.drawn_by_web("/money"));
            assert!(f.drawn_by_web("/money/transfers/connectivity"));
            assert!(f.drawn_by_web("/accounts/accounts/12"));
            assert!(f.drawn_by_web("/accounts"));
            assert!(f.drawn_by_web("/money/transfers"));
            assert!(f.drawn_by_web("/money/bill-payments"));
            assert!(f.drawn_by_web("/identity/account"));
            assert!(f.drawn_by_web("/money/settlement"));
            assert!(f.drawn_by_web("/money/settlement/batches/7"));
            assert!(!f.drawn_by_web("/money/settlement/files"));
            assert!(f.drawn_by_web("/identity/users"));
            assert!(!f.drawn_by_web("/identity/users/3"));
            assert!(!f.drawn_by_web("/identity/sign-in"));
            assert!(!f.drawn_by_web("/money/transfers/transfers"));
            assert!(f.drawn_by_web("/accounts/external"));
            assert!(f.drawn_by_web("/money/bill-payments/bills"));
            assert!(f.drawn_by_web("/money/bill-payments/billers"));
            let cards: Vec<_> = f
                .cards(Role::User)
                .iter()
                .map(|c| c.name.as_str())
                .collect();
            assert_eq!(
                cards,
                [
                    "Identity",
                    "Account Management",
                    "Funds Transfer",
                    "Bill Payment",
                ],
                "Money is for admins only"
            );
        }
    }

    /// Each page the Bank sends to the frontend has a route there (`PAGES` in
    /// frontend/src/App.tsx). One without would go back to the Bank, which would send it
    /// to the frontend again, for good.
    #[test]
    fn the_frontend_draws_every_listed_page() {
        let app = include_str!("../../../frontend/src/App.tsx");
        let table = &app[app.find("export const PAGES").expect("PAGES in App.tsx")..];
        let table = &table[..table.find("};").expect("the end of PAGES")];
        for text in [
            include_str!("../../../k8s/bank/functions.toml"),
            include_str!("../functions.compose.toml"),
        ] {
            let web = Functions::parse(text).unwrap().web.unwrap();
            assert!(!web.pages.is_empty());
            for page in &web.pages {
                assert!(
                    table.contains(&format!("\"{page}\":")),
                    "{page} is in a function list but not in App.tsx's PAGES"
                );
            }
        }
    }

    #[test]
    fn web_pages() {
        let with_web = |web: &str| {
            Functions::parse(&format!(
                "{LIST}
[web]
{web}"
            ))
        };
        let f = with_web(
            "url = \"http://frontend:8080/\"
pages = [\"/money/activity\"]",
        )
        .unwrap();
        assert_eq!(f.web().unwrap().url, "http://frontend:8080");
        assert!(f.drawn_by_web("/money/activity"));
        assert!(!f.drawn_by_web("/money/activity/x"));
        assert!(!f.drawn_by_web("/money"));
        assert!(!f.drawn_by_web("/"));
        let f = with_web(
            "url = \"http://f\"
pages = [\"/accounts/accounts/:id\"]",
        )
        .unwrap();
        assert!(f.drawn_by_web("/accounts/accounts/12"));
        for no in [
            "/accounts/accounts",
            "/accounts/accounts/",
            "/accounts/accounts/12/x",
            "/accounts/12",
        ] {
            assert!(!f.drawn_by_web(no), "{no}");
        }
        assert!(
            !Functions::parse(LIST)
                .unwrap()
                .drawn_by_web("/money/activity")
        );
        for bad in [
            "url = \"ftp://frontend\"",
            "url = \"https://frontend:8443\"",
            "url = \"http://f\"
pages = [\"money\"]",
            "url = \"http://f\"
pages = [\"/money/\"]",
            "url = \"http://f\"
pages = [\"/assets/x\"]",
            "url = \"http://f\"
pages = [\"/a/../b\"]",
            "url = \"http://f\"
pages = [\"/a?b=1\"]",
            "url = \"http://f\"
other = 1",
            "url = \"http://f\"
pages = [\"/a/:\"]",
            "url = \"http://f\"
pages = [\"/a/b:c\"]",
        ] {
            assert!(with_web(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn plain_paths() {
        for ok in ["/money", "/money/payments?x=1", "/a-b_c/1"] {
            assert!(plain_path(ok), "{ok}");
        }
        for bad in [
            "money",
            "/money/../identity",
            "/money/./x",
            "//evil",
            "/a\\b",
            "/money/%2e%2e/identity",
            "/money/%2F",
            "/x/..",
            "/x%00",
        ] {
            assert!(!plain_path(bad), "{bad}");
        }
    }
}
