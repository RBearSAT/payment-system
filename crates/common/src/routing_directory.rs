//! The routing directory: which bank each US routing number belongs to.
//!
//! It's loaded from the Federal Reserve's **FedACH Participant directory**
//! (`FedACHdir.txt`), which lists every routing number that can receive ACH payments.
//! The file isn't in this repository: the Federal Reserve Banks publish it under their own
//! terms of use, so whoever runs the system downloads it from frbservices.org and loads it
//! (Accounts app → Routing directory, or `PUT /routing-directory` on the Broker).
//!
//! Once it's loaded, a US bank account can only be opened with a routing number that's in
//! it, and the account shows the bank's name. While it's empty, routing numbers are only
//! checked for their check digit (as before).
//!
//! The file has one fixed-width record per line (155 characters, 1-based columns):
//!
//! | Columns | Field |
//! |---|---|
//! | 1–9     | Routing number |
//! | 10      | Office code: `O` main office, `B` branch |
//! | 11–19   | Servicing Federal Reserve Bank's routing number |
//! | 20      | Record type: `0` a Federal Reserve Bank, `1` send to this routing number, `2` send to the new routing number |
//! | 21–26   | Change date, MMDDYY |
//! | 27–35   | New routing number (record type 2; otherwise zeros) |
//! | 36–71   | Bank name |
//! | 72–107  | Address |
//! | 108–127 | City |
//! | 128–129 | State |
//! | 130–134 | ZIP code |
//! | 135–138 | ZIP+4 extension |
//! | 139–148 | Telephone (area code, prefix, suffix) |
//! | 149     | Institution status code |
//! | 150     | Data view code |
//! | 151–155 | Filler |

use std::collections::HashMap;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::account_rules;

/// Shortest record we accept: up to the data view code (column 150), so a file whose
/// trailing filler was trimmed still loads.
const MIN_LINE: usize = 150;
const MAX_LINE: usize = 155;

/// Where an entry's payments go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordType {
    /// The routing number is a Federal Reserve Bank's own.
    FederalReserveBank,
    /// Payments go to this routing number.
    Active,
    /// The routing number was replaced: payments go to `new_routing_number`.
    Replaced,
}

impl RecordType {
    pub const ALL: [Self; 3] = [Self::FederalReserveBank, Self::Active, Self::Replaced];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::FederalReserveBank => "federal_reserve_bank",
            Self::Active => "active",
            Self::Replaced => "replaced",
        }
    }

    /// The code used in the file (and the database): 0, 1 or 2.
    pub fn code(self) -> i16 {
        match self {
            Self::FederalReserveBank => 0,
            Self::Active => 1,
            Self::Replaced => 2,
        }
    }

    pub fn from_code(code: i16) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.code() == code)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::FederalReserveBank => "Federal Reserve Bank",
            Self::Active => "Active",
            Self::Replaced => "Replaced",
        }
    }
}

string_enum!(RecordType, "record type");

/// One routing number in the directory: what `GET /routing-directory/{routing_number}`
/// returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingEntry {
    pub routing_number: String,
    /// The bank's main office (`true`) or a branch.
    pub main_office: bool,
    /// The routing number of the Federal Reserve Bank that serves it.
    pub servicing_frb: String,
    pub record_type: RecordType,
    /// When the Federal Reserve last changed this entry.
    pub change_date: Option<NaiveDate>,
    /// For a replaced routing number: the one to use instead.
    pub new_routing_number: Option<String>,
    /// As the Federal Reserve lists it, e.g. "JPMORGAN CHASE BANK, NA".
    pub bank_name: String,
    pub address: String,
    pub city: String,
    /// Two-letter state or territory code.
    pub state: String,
    /// "12345" or "12345-6789".
    pub zip: String,
    /// "212-555-0100", or "" if none is listed.
    pub phone: String,
}

impl RoutingEntry {
    /// "NEW YORK, NY".
    pub fn location(&self) -> String {
        match (self.city.is_empty(), self.state.is_empty()) {
            (false, false) => format!("{}, {}", self.city, self.state),
            (false, true) => self.city.clone(),
            (true, _) => self.state.clone(),
        }
    }
}

/// Response of `GET /routing-directory`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DirectoryStatus {
    /// Routing numbers loaded; 0 means the directory hasn't been loaded, and routing
    /// numbers are only checked for their check digit.
    pub entries: i64,
    pub loaded_at: Option<DateTime<Utc>>,
    /// The latest change date in the file: roughly how current it is.
    pub latest_change: Option<NaiveDate>,
}

impl DirectoryStatus {
    pub fn is_loaded(&self) -> bool {
        self.entries > 0
    }
}

/// Response of `PUT /routing-directory`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectoryLoaded {
    /// Routing numbers now in the directory (the old ones are all replaced).
    pub entries: i64,
    /// US bank accounts whose bank name changed (filled in, or renamed) by this load.
    pub accounts_updated: i64,
}

/// Parse a FedACH directory file. Blank lines are skipped; any other line that isn't a
/// valid record fails the whole file, with its line number, so a wrong or damaged file
/// is never half-loaded.
pub fn parse_fedach(file: &[u8]) -> Result<Vec<RoutingEntry>, String> {
    let first = file.iter().find(|b| !b.is_ascii_whitespace());
    if matches!(first, Some(b'{' | b'[' | b'<')) {
        return Err(
            "this looks like JSON or XML; load the fixed-width text version of the \
                    FedACH directory (FedACHdir.txt)"
                .into(),
        );
    }

    let mut entries = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    for (i, raw) in file.split(|&b| b == b'\n').enumerate() {
        let n = i + 1;
        let line = trim_end(raw);
        if line.is_empty() {
            continue;
        }
        let entry = parse_line(line).map_err(|e| format!("line {n}: {e}"))?;
        if let Some(first) = seen.insert(entry.routing_number.clone(), n) {
            return Err(format!(
                "line {n}: routing number {} is already on line {first}",
                entry.routing_number
            ));
        }
        entries.push(entry);
    }
    if entries.is_empty() {
        return Err("the file has no routing numbers".into());
    }
    Ok(entries)
}

/// Drop trailing spaces, tabs and the CR of a CRLF line ending.
fn trim_end(line: &[u8]) -> &[u8] {
    let end = line
        .iter()
        .rposition(|b| !matches!(b, b' ' | b'\t' | b'\r'))
        .map_or(0, |p| p + 1);
    &line[..end]
}

fn parse_line(line: &[u8]) -> Result<RoutingEntry, String> {
    if !(MIN_LINE..=MAX_LINE).contains(&line.len()) {
        return Err(format!(
            "a record is {MAX_LINE} characters long, but this line has {} \
             (is this the FedACH directory?)",
            line.len()
        ));
    }
    // Text fields are ASCII in practice; read any other byte as Latin-1 rather than fail.
    let field = |from: usize, to: usize| -> String {
        line[from - 1..to]
            .iter()
            .map(|&b| b as char)
            .collect::<String>()
            .trim()
            .to_string()
    };

    let routing_number = routing(&field(1, 9)).map_err(|e| format!("routing number: {e}"))?;
    let main_office = match field(10, 10).as_str() {
        "O" => true,
        "B" => false,
        _ => return Err("office code must be O or B".into()),
    };
    let servicing_frb = field(11, 19);
    if !is_digits(&servicing_frb, 9) {
        return Err("servicing Federal Reserve Bank must be 9 digits".into());
    }
    let record_type = match field(20, 20).as_str() {
        "0" => RecordType::FederalReserveBank,
        "1" => RecordType::Active,
        "2" => RecordType::Replaced,
        _ => return Err("record type must be 0, 1 or 2".into()),
    };
    let change_date = change_date(&field(21, 26))?;
    let new_routing_number = match (record_type, field(27, 35)) {
        (RecordType::Replaced, new) => {
            let new = routing(&new).map_err(|e| format!("new routing number: {e}"))?;
            if new == routing_number {
                return Err("a replaced routing number can't be replaced by itself".into());
            }
            Some(new)
        }
        _ => None,
    };
    let bank_name = field(36, 71);
    if bank_name.is_empty() {
        return Err("bank name is missing".into());
    }
    let zip = match (field(130, 134), field(135, 138)) {
        (zip, ext) if ext.is_empty() || ext == "0000" => zip,
        (zip, ext) => format!("{zip}-{ext}"),
    };
    let phone = match (field(139, 141), field(142, 144), field(145, 148)) {
        (a, p, s) if is_digits(&a, 3) && is_digits(&p, 3) && is_digits(&s, 4) && a != "000" => {
            format!("{a}-{p}-{s}")
        }
        _ => String::new(),
    };

    Ok(RoutingEntry {
        routing_number,
        main_office,
        servicing_frb,
        record_type,
        change_date,
        new_routing_number,
        bank_name,
        address: field(72, 107),
        city: field(108, 127),
        state: field(128, 129),
        zip,
        phone,
    })
}

/// A routing number field: 9 digits with a valid check digit. (All zeros passes the
/// check digit, but the file uses it to mean "none".)
fn routing(s: &str) -> Result<String, String> {
    if !is_digits(s, 9) {
        return Err("must be 9 digits".into());
    }
    if s == "000000000" {
        return Err("is missing (all zeros)".into());
    }
    account_rules::routing_number(s)
}

/// MMDDYY; blank or all zeros means none.
fn change_date(s: &str) -> Result<Option<NaiveDate>, String> {
    if s.is_empty() || s.bytes().all(|b| b == b'0') {
        return Ok(None);
    }
    let bad = || format!("change date {s:?} isn't a date (MMDDYY)");
    if !is_digits(s, 6) {
        return Err(bad());
    }
    let num = |r: std::ops::Range<usize>| s[r].parse::<u32>().map_err(|_| bad());
    let (month, day, yy) = (num(0..2)?, num(2..4)?, num(4..6)?);
    // The directory started in the 1990s: 70–99 are 19xx, the rest 20xx.
    let year = if yy >= 70 { 1900 + yy } else { 2000 + yy };
    NaiveDate::from_ymd_opt(year as i32, month, day)
        .map(Some)
        .ok_or_else(bad)
}

fn is_digits(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_digit())
}

/// Build one record in the file's layout, for the tests.
#[cfg(test)]
fn fedach_line(
    routing: &str,
    record_type: char,
    new_routing: &str,
    name: &str,
    city: &str,
    state: &str,
) -> String {
    format!(
        "{routing:9}O011000015{record_type}112524{new_routing:9}{name:36}{addr:36}{city:20}{state:2}{zip:5}{ext:4}{phone:10}11     ",
        addr = "1 MAIN STREET",
        zip = "10001",
        ext = "0000",
        phone = "2125550100",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(routing: &str, kind: char, new: &str, name: &str) -> String {
        fedach_line(routing, kind, new, name, "NEW YORK", "NY")
    }

    #[test]
    fn a_record_is_155_characters() {
        assert_eq!(line("021000021", '1', "000000000", "A BANK").len(), 155);
    }

    #[test]
    fn parses_every_field() {
        let file = format!(
            "{}\r\n\n{}\n",
            line("021000021", '1', "000000000", "JPMORGAN CHASE BANK, NA"),
            line("011000015", '2', "021000021", "OLD BANK")
        );
        let entries = parse_fedach(file.as_bytes()).unwrap();
        assert_eq!(entries.len(), 2);
        let e = &entries[0];
        assert_eq!(e.routing_number, "021000021");
        assert!(e.main_office);
        assert_eq!(e.servicing_frb, "011000015");
        assert_eq!(e.record_type, RecordType::Active);
        assert_eq!(e.change_date, NaiveDate::from_ymd_opt(2024, 11, 25));
        assert_eq!(e.new_routing_number, None);
        assert_eq!(e.bank_name, "JPMORGAN CHASE BANK, NA");
        assert_eq!(e.address, "1 MAIN STREET");
        assert_eq!(e.location(), "NEW YORK, NY");
        assert_eq!(e.zip, "10001");
        assert_eq!(e.phone, "212-555-0100");
        assert_eq!(entries[1].record_type, RecordType::Replaced);
        assert_eq!(entries[1].new_routing_number.as_deref(), Some("021000021"));
    }

    #[test]
    fn accepts_trimmed_filler() {
        let l = line("021000021", '1', "000000000", "A BANK");
        assert_eq!(parse_fedach(l.trim_end().as_bytes()).unwrap().len(), 1);
    }

    #[test]
    fn refuses_bad_files_with_the_line_number() {
        let good = line("021000021", '1', "000000000", "A BANK");
        let err = |file: String| parse_fedach(file.as_bytes()).unwrap_err();

        assert!(err(String::new()).contains("no routing numbers"));
        assert!(err(r#"{"fedACHParticipants": []}"#.into()).contains("JSON"));
        assert!(err(format!("{good}\nrouting,name\n")).starts_with("line 2:"));
        let bad_check = line("021000022", '1', "000000000", "A BANK");
        assert!(err(format!("{good}\n{bad_check}")).contains("line 2: routing number"));
        assert!(err(format!("{good}\n{good}")).contains("already on line 1"));
        let bad_type = line("011000015", '7', "000000000", "A BANK");
        assert!(err(bad_type).contains("record type"));
        let replaced_without_new = line("011000015", '2', "000000000", "A BANK");
        assert!(err(replaced_without_new).contains("new routing number"));
        let no_name = line("011000015", '1', "000000000", "");
        assert!(err(no_name).contains("bank name"));
        let mut bad_office = good.clone().into_bytes();
        bad_office[9] = b'X';
        assert!(err(String::from_utf8(bad_office).unwrap()).contains("office code"));
        let mut bad_date = good.into_bytes();
        bad_date[20..26].copy_from_slice(b"133124");
        assert!(err(String::from_utf8(bad_date).unwrap()).contains("change date"));
    }
}
