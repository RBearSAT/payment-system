//! Routing directory endpoints (see `common::routing_directory`):
//!
//! | Method | Path                                  | What                                    |
//! |--------|---------------------------------------|-----------------------------------------|
//! | GET    | `/routing-directory`                  | How many routing numbers, loaded when   |
//! | PUT    | `/routing-directory`                  | Replace it with a FedACH directory file (the raw file as the body) |
//! | GET    | `/routing-directory/{routing_number}` | One routing number's bank; 404 if absent |
//!
//! [`check_us_routing`] is what opening a US bank account calls.
//!
//! Loading and opening are kept apart with a table lock: a load takes `EXCLUSIVE`, an
//! open takes `SHARE`. So an open waits for a load in progress and then sees the new
//! directory, and a load waits for opens in progress, so its bank-name refresh covers
//! them too.

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    routing::get,
};
use chrono::{DateTime, NaiveDate, Utc};
use common::{
    account_rules,
    routing_directory::{DirectoryLoaded, DirectoryStatus, RecordType, RoutingEntry, parse_fedach},
};
use sqlx::PgConnection;

use crate::{AppState, error::AppError};

/// The full directory is about 3 MB; leave plenty of room.
const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;

const COLUMNS: &str = "routing_number, main_office, servicing_frb, record_type, change_date, \
    new_routing_number, bank_name, address, city, state, zip, phone";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/routing-directory",
            get(status)
                .put(load)
                .layer(DefaultBodyLimit::max(MAX_FILE_BYTES)),
        )
        .route("/routing-directory/{routing_number}", get(lookup))
}

#[derive(sqlx::FromRow)]
struct Row {
    routing_number: String,
    main_office: bool,
    servicing_frb: String,
    record_type: i16,
    change_date: Option<NaiveDate>,
    new_routing_number: Option<String>,
    bank_name: String,
    address: String,
    city: String,
    state: String,
    zip: String,
    phone: String,
}

impl Row {
    fn into_entry(self) -> Result<RoutingEntry, AppError> {
        Ok(RoutingEntry {
            record_type: RecordType::from_code(self.record_type)
                .ok_or_else(|| AppError::Internal("bad routing record type".into()))?,
            routing_number: self.routing_number,
            main_office: self.main_office,
            servicing_frb: self.servicing_frb,
            change_date: self.change_date,
            new_routing_number: self.new_routing_number,
            bank_name: self.bank_name,
            address: self.address,
            city: self.city,
            state: self.state,
            zip: self.zip,
            phone: self.phone,
        })
    }
}

async fn status(State(s): State<AppState>) -> Result<Json<DirectoryStatus>, AppError> {
    let (entries, loaded_at, latest_change) =
        sqlx::query_as::<_, (i64, Option<DateTime<Utc>>, Option<NaiveDate>)>(
            "SELECT count(*), max(loaded_at), max(change_date) FROM routing_directory",
        )
        .fetch_one(&s.db)
        .await?;
    Ok(Json(DirectoryStatus {
        entries,
        loaded_at,
        latest_change,
    }))
}

async fn lookup(
    State(s): State<AppState>,
    Path(routing_number): Path<String>,
) -> Result<Json<RoutingEntry>, AppError> {
    let routing = account_rules::routing_number(&routing_number).map_err(AppError::BadRequest)?;
    let row = sqlx::query_as::<_, Row>(&format!(
        "SELECT {COLUMNS} FROM routing_directory WHERE routing_number = $1"
    ))
    .bind(&routing)
    .fetch_one(&s.db)
    .await?;
    Ok(Json(row.into_entry()?))
}

/// Replace the directory with the file in the body, all at once: if the file is invalid
/// nothing changes. Then refresh the bank name of every US bank account.
async fn load(State(s): State<AppState>, body: Bytes) -> Result<Json<DirectoryLoaded>, AppError> {
    let entries = parse_fedach(&body).map_err(AppError::BadRequest)?;

    // One array per column, inserted with a single UNNEST.
    let mut cols = Columns::default();
    for e in entries {
        cols.push(e);
    }

    let mut tx = s.db.begin().await?;
    sqlx::query("LOCK TABLE routing_directory IN EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM routing_directory")
        .execute(&mut *tx)
        .await?;
    let inserted = sqlx::query(&format!(
        "INSERT INTO routing_directory ({COLUMNS})
         SELECT * FROM UNNEST($1::text[], $2::bool[], $3::text[], $4::int2[], $5::date[],
                              $6::text[], $7::text[], $8::text[], $9::text[], $10::text[],
                              $11::text[], $12::text[])"
    ))
    .bind(&cols.routing_number)
    .bind(&cols.main_office)
    .bind(&cols.servicing_frb)
    .bind(&cols.record_type)
    .bind(&cols.change_date)
    .bind(&cols.new_routing_number)
    .bind(&cols.bank_name)
    .bind(&cols.address)
    .bind(&cols.city)
    .bind(&cols.state)
    .bind(&cols.zip)
    .bind(&cols.phone)
    .execute(&mut *tx)
    .await?
    .rows_affected();

    // Accounts keep their bank name if their routing number is no longer listed.
    let accounts_updated = sqlx::query(
        "UPDATE accounts a SET bank_name = r.bank_name
         FROM routing_directory r
         WHERE a.routing_number = r.routing_number
           AND a.bank_name IS DISTINCT FROM r.bank_name",
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;

    tracing::info!(
        entries = inserted,
        accounts_updated,
        "routing directory loaded"
    );
    Ok(Json(DirectoryLoaded {
        entries: inserted as i64,
        accounts_updated: accounts_updated as i64,
    }))
}

#[derive(Default)]
struct Columns {
    routing_number: Vec<String>,
    main_office: Vec<bool>,
    servicing_frb: Vec<String>,
    record_type: Vec<i16>,
    change_date: Vec<Option<NaiveDate>>,
    new_routing_number: Vec<Option<String>>,
    bank_name: Vec<String>,
    address: Vec<String>,
    city: Vec<String>,
    state: Vec<String>,
    zip: Vec<String>,
    phone: Vec<String>,
}

impl Columns {
    fn push(&mut self, e: RoutingEntry) {
        self.routing_number.push(e.routing_number);
        self.main_office.push(e.main_office);
        self.servicing_frb.push(e.servicing_frb);
        self.record_type.push(e.record_type.code());
        self.change_date.push(e.change_date);
        self.new_routing_number.push(e.new_routing_number);
        self.bank_name.push(e.bank_name);
        self.address.push(e.address);
        self.city.push(e.city);
        self.state.push(e.state);
        self.zip.push(e.zip);
        self.phone.push(e.phone);
    }
}

/// Check a (checksum-valid) routing number for a new US bank account, inside the
/// transaction that opens it. `Ok(Ok(Some(bank)))` if it's in the directory,
/// `Ok(Ok(None))` if the directory hasn't been loaded (nothing more to check), and
/// `Ok(Err(reason))` if it can't be used (the reason is safe to show users).
pub async fn check_us_routing(
    conn: &mut PgConnection,
    routing_number: &str,
) -> Result<Result<Option<String>, String>, AppError> {
    // Held until the account is inserted: see the module docs.
    sqlx::query("LOCK TABLE routing_directory IN SHARE MODE")
        .execute(&mut *conn)
        .await?;
    let found = sqlx::query_as::<_, (String, i16, Option<String>)>(
        "SELECT bank_name, record_type, new_routing_number
         FROM routing_directory WHERE routing_number = $1",
    )
    .bind(routing_number)
    .fetch_optional(&mut *conn)
    .await?;

    Ok(match found {
        Some((_, 2, Some(new))) => Err(format!(
            "routing number {routing_number} has been replaced by {new}: please use that"
        )),
        Some((bank, _, _)) => Ok(Some(bank)),
        None => {
            let loaded: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM routing_directory)")
                    .fetch_one(&mut *conn)
                    .await?;
            if loaded {
                Err(format!(
                    "routing number {routing_number} isn't in the Federal Reserve's routing \
                     directory: please check it"
                ))
            } else {
                Ok(None)
            }
        }
    })
}
