//! SEC filings of the companies in the AI trade, from EDGAR's JSON list for
//! each company. EDGAR's feed of all companies is not used: it is mostly
//! funds, trusts and small companies.

use super::net::http;
use super::news::NewsItem;
use super::news_store::state_dir;
use crate::alerts::significance::ai_company;
use crate::env::env_value;
use crate::fundamentals::CompanyFacts;
use chrono::DateTime;
use reqwest::{StatusCode, Url};
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Stands for every AI company in a `feeds.txt` line.
const PLACEHOLDER: &str = "{AI}";
const LISTS: &str = "https://data.sec.gov/submissions/CIK";
const MAX_AGE_SECONDS: i64 = 90 * 24 * 60 * 60;

/// Ticker and SEC company number, from
/// <https://www.sec.gov/files/company_tickers.json>.
const COMPANIES: [(&str, u32); 35] = [
    ("NVDA", 1045810),
    ("AMD", 2488),
    ("AVGO", 1730168),
    ("MRVL", 1835632),
    ("INTC", 50863),
    ("QCOM", 804328),
    ("ARM", 1973239),
    ("TSM", 1046179),
    ("ASML", 937966),
    ("AMAT", 6951),
    ("LRCX", 707549),
    ("MU", 723125),
    ("SNDK", 2023554),
    ("ANET", 1596532),
    ("COHR", 820318),
    ("LITE", 1633978),
    ("AAOI", 1158114),
    ("DELL", 1571996),
    ("SMCI", 1375365),
    ("VRT", 1674101),
    ("MSFT", 789019),
    ("AMZN", 1018724),
    ("GOOGL", 1652044),
    ("META", 1326801),
    ("ORCL", 1341439),
    ("CRWV", 1769628),
    ("NBIS", 1513845),
    ("IREN", 1878848),
    ("SPCX", 1181412),
    ("AAPL", 320193),
    ("TSLA", 1318605),
    ("PLTR", 1321655),
    ("CEG", 1868275),
    ("VST", 1692819),
    ("GEV", 1996810),
];

/// More companies whose accounts can be read. Not in the list above, which
/// also decides whose filings are news.
const OTHERS: [(&str, u32); 4] = [
    ("JPM", 19617),
    ("KO", 21344),
    ("RIVN", 1874178),
    ("RY", 1000275),
];

const FACTS: &str = "https://data.sec.gov/api/xbrl/companyfacts/CIK";
/// Accounts change a few times a year.
const FACTS_KEPT_SECONDS: i64 = 24 * 60 * 60;
/// After a refusal the SEC is left alone for this long.
const PAUSE_SECONDS: i64 = 60 * 60;

/// Forms that report something new, and what they are. Left out are the
/// routine ones, such as insider trades, banks' notes and proxies.
const FORMS: [(&str, &str); 11] = [
    ("8-K", "Current report"),
    ("10-K", "Annual report"),
    ("10-Q", "Quarterly report"),
    ("6-K", "Current report"),
    ("20-F", "Annual report"),
    ("S-1", "Share offering"),
    ("S-4", "Merger or exchange offer"),
    ("F-1", "Share offering"),
    ("F-4", "Merger or exchange offer"),
    ("SC 13D", "Stake above 5%"),
    ("SCHEDULE 13D", "Stake above 5%"),
];

/// What the numbered items of an 8-K are about, shortened.
const ITEMS: [(&str, &str); 28] = [
    ("1.01", "Major agreement"),
    ("1.02", "Major agreement ended"),
    ("1.03", "Bankruptcy"),
    ("1.05", "Cybersecurity incident"),
    ("2.01", "Acquisition or sale completed"),
    ("2.02", "Results"),
    ("2.03", "New debt"),
    ("2.04", "Debt due early"),
    ("2.05", "Restructuring costs"),
    ("2.06", "Impairment"),
    ("3.01", "Listing notice"),
    ("3.02", "Unregistered share sale"),
    ("3.03", "Change to shareholder rights"),
    ("4.01", "Auditor change"),
    ("4.02", "Past results unreliable"),
    ("5.01", "Change of control"),
    ("5.02", "Executive or director change"),
    ("5.03", "Bylaw change"),
    ("5.04", "Employee plan trading pause"),
    ("5.05", "Ethics code change"),
    ("5.06", "Shell company change"),
    ("5.07", "Shareholder vote"),
    ("5.08", "Director nominations"),
    ("6.01", "Asset-backed securities"),
    ("7.01", "Investor disclosure"),
    ("8.01", "Other events"),
    ("9.01", "Exhibits"),
    ("1.04", "Mine safety"),
];
/// Attached to most 8-Ks, so it says nothing about them.
const EXHIBITS: &str = "9.01";

/// One address for each AI company if the line has the placeholder.
pub fn expand(url: &str) -> Vec<String> {
    if !url.contains(PLACEHOLDER) {
        return vec![url.to_string()];
    }
    COMPANIES
        .iter()
        .map(|(_, cik)| url.replace(PLACEHOLDER, &format!("{cik:010}")))
        .collect()
}

pub fn is_filing_list(feed_url: &str) -> bool {
    feed_url.starts_with(LISTS)
}

/// Whether it came from EDGAR's feed of every company, which older versions
/// read and whose filings are still in the database.
pub fn is_any_company(item: &NewsItem) -> bool {
    Url::parse(&item.feed_url).is_ok_and(|url| {
        url.path().ends_with("/browse-edgar")
            && url
                .query_pairs()
                .any(|(key, value)| key == "action" && value == "getcurrent")
    })
}

/// Reads a company's list into headlines such as "Nvidia (NVDA) 8-K: Results".
pub fn parse_filings(body: &[u8], now: i64) -> Result<Vec<NewsItem>, String> {
    let data: Value =
        serde_json::from_slice(body).map_err(|err| format!("not a filing list: {err}"))?;
    let cik: u32 = match &data["cik"] {
        Value::String(cik) => cik.parse().ok(),
        cik => cik.as_u64().and_then(|cik| cik.try_into().ok()),
    }
    .ok_or("the filing list has no company number")?;
    let ticker = COMPANIES
        .iter()
        .find(|(_, number)| *number == cik)
        .map(|(ticker, _)| *ticker);
    let company = match ticker.map(|ticker| (ticker, ai_company(ticker))) {
        Some((ticker, Some(name))) if !name.eq_ignore_ascii_case(ticker) => {
            format!("{name} ({ticker})")
        }
        Some((ticker, _)) => ticker.to_string(),
        None => data["name"].as_str().unwrap_or("Unknown").to_string(),
    };

    // One array for each column, all in the same order.
    let recent = &data["filings"]["recent"];
    let accessions = recent["accessionNumber"]
        .as_array()
        .ok_or("the filing list has no filings")?;
    let text = |column: &str, row: usize| recent[column][row].as_str().unwrap_or_default();
    Ok((0..accessions.len())
        .filter_map(|row| {
            let form = text("form", row);
            let base = form.trim_end_matches("/A");
            let (_, kind) = FORMS.iter().find(|(name, _)| *name == base)?;
            let accepted = DateTime::parse_from_rfc3339(text("acceptanceDateTime", row)).ok()?;
            let datetime = accepted.timestamp();
            if now - datetime > MAX_AGE_SECONDS {
                return None;
            }
            let accession = text("accessionNumber", row);
            let subject = subject(text("items", row)).unwrap_or_else(|| kind.to_string());
            Some(NewsItem {
                datetime,
                headline: format!("{company} {form}: {subject}"),
                source: "SEC".to_string(),
                url: format!(
                    "https://www.sec.gov/Archives/edgar/data/{cik}/{}/{}",
                    accession.replace('-', ""),
                    text("primaryDocument", row)
                ),
                related: ticker.unwrap_or_default().to_string(),
                ..NewsItem::default()
            })
        })
        .collect())
}

/// "2.02,9.01" as words. None without a known item.
fn subject(items: &str) -> Option<String> {
    let mut items: Vec<&str> = items.split(',').map(str::trim).collect();
    if items.len() > 1 {
        items.retain(|item| *item != EXHIBITS);
    }
    let subjects: Vec<&str> = items
        .iter()
        .filter_map(|item| ITEMS.iter().find(|(number, _)| number == item))
        .map(|(_, subject)| *subject)
        .collect();
    (!subjects.is_empty()).then(|| subjects.join(", "))
}

/// The SEC's number for a ticker, for the companies the app knows.
#[allow(dead_code)] // Until the valuation screen uses it.
pub fn company_number(ticker: &str) -> Option<u32> {
    COMPANIES
        .iter()
        .chain(&OTHERS)
        .find(|(known, _)| known.eq_ignore_ascii_case(ticker))
        .map(|(_, cik)| *cik)
}

/// A company's accounts and how old the saved copy is.
#[allow(dead_code)] // Until the valuation screen uses it.
#[derive(Clone, Debug)]
pub struct SavedFacts {
    pub(crate) facts: CompanyFacts,
    pub(crate) age_seconds: i64,
    /// Why an old copy is used, if it is.
    pub(crate) stale_because: Option<String>,
}

/// A company's accounts from the SEC, at most once a day for each; a copy is
/// kept in the state folder. Blocks for some seconds the first time, so never
/// call it from the thread that draws.
#[allow(dead_code)] // Until the valuation screen uses it.
pub fn company_facts(ticker: &str) -> Result<SavedFacts, String> {
    static REFUSED_AT: AtomicI64 = AtomicI64::new(0);
    let cik = company_number(ticker)
        .ok_or_else(|| format!("{ticker} is not in the list of SEC company numbers"))?;
    let now = seconds(SystemTime::now());
    load_facts(&state_dir().join("companyfacts"), cik, now, |url| {
        if now - REFUSED_AT.load(Ordering::Relaxed) < PAUSE_SECONDS {
            return Err("the SEC refused a request within the last hour".to_string());
        }
        let response = http()
            .get(url)
            .header(reqwest::header::USER_AGENT, user_agent())
            .timeout(Duration::from_secs(60))
            .send()
            .map_err(|err| format!("the SEC can't be reached: {}", err.without_url()))?;
        match response.status() {
            StatusCode::OK => response
                .bytes()
                .map(|body| body.to_vec())
                .map_err(|err| format!("the SEC's answer broke off: {}", err.without_url())),
            StatusCode::NOT_FOUND => Err("the SEC has no accounts for it".to_string()),
            status => {
                if matches!(status.as_u16(), 403 | 429) {
                    REFUSED_AT.store(now, Ordering::Relaxed);
                }
                Err(format!("the SEC answered {}", status.as_u16()))
            }
        }
    })
}

/// As for the feeds: who is asking, with a contact address when one is set.
fn user_agent() -> String {
    let name = concat!("Rominals/", env!("CARGO_PKG_VERSION"));
    env_value("ROMINALS_USER_AGENT").unwrap_or_else(|| match env_value("ROMINALS_CONTACT_EMAIL") {
        Some(email) => format!("{name} ({email})"),
        None => name.to_string(),
    })
}

fn seconds(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}

/// From the saved copy while it is new enough, else from `get`; and from an
/// old copy when that fails.
fn load_facts(
    folder: &Path,
    cik: u32,
    now: i64,
    get: impl FnOnce(&str) -> Result<Vec<u8>, String>,
) -> Result<SavedFacts, String> {
    let path = folder.join(format!("CIK{cik:010}.json"));
    let saved = || {
        let age = now - seconds(fs::metadata(&path).ok()?.modified().ok()?);
        let facts = CompanyFacts::parse(&fs::read(&path).ok()?).ok()?;
        Some((facts, age.max(0)))
    };
    let old = saved();
    if let Some((facts, age_seconds)) = &old
        && *age_seconds < FACTS_KEPT_SECONDS
    {
        return Ok(SavedFacts {
            facts: facts.clone(),
            age_seconds: *age_seconds,
            stale_because: None,
        });
    }
    let fetched = get(&format!("{FACTS}{cik:010}.json")).and_then(|body| {
        // An error page must never replace a good copy.
        let facts = CompanyFacts::parse(&body)?;
        Ok((facts, body))
    });
    match (fetched, old) {
        (Ok((facts, body)), _) => {
            // Another copy of the app may be reading, so it is swapped in
            // whole. Without a saved copy it is only fetched again.
            let part = folder.join(format!("CIK{cik:010}.{}.part", std::process::id()));
            let _ = fs::create_dir_all(folder)
                .and_then(|()| fs::write(&part, body))
                .and_then(|()| fs::rename(&part, &path));
            Ok(SavedFacts {
                facts,
                age_seconds: 0,
                stale_because: None,
            })
        }
        (Err(reason), Some((facts, age_seconds))) => Ok(SavedFacts {
            facts,
            age_seconds,
            stale_because: Some(reason),
        }),
        (Err(reason), None) => Err(reason),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const LIST: &str = "https://data.sec.gov/submissions/CIK{AI}.json";
    const NOW: i64 = 1_798_040_000;

    #[test]
    fn placeholder_becomes_one_list_per_ai_company() {
        let lists = expand(LIST);
        assert_eq!(lists.len(), COMPANIES.len());
        assert_eq!(
            lists[0],
            "https://data.sec.gov/submissions/CIK0001045810.json"
        );
        assert!(lists.iter().all(|url| is_filing_list(url)));
        assert_eq!(expand("https://a.com/rss"), ["https://a.com/rss"]);
        // Every one has a name to show.
        for (ticker, _) in COMPANIES {
            assert!(ai_company(ticker).is_some(), "{ticker}");
        }
    }

    #[test]
    fn filings_say_who_filed_and_what_about() {
        let body = json!({"cik": "0001045810", "name": "NVIDIA CORP", "filings": {"recent": {
            "accessionNumber": ["0001045810-26-000009", "0001045810-26-000008",
                "0001045810-26-000007", "0001045810-26-000006", "0001045810-20-000001"],
            "acceptanceDateTime": ["2026-12-23T21:41:54.000Z", "2026-12-22T21:41:54.000Z",
                "2026-12-21T21:41:54.000Z", "2026-12-20T21:41:54.000Z", "2020-01-01T21:41:54.000Z"],
            "form": ["8-K", "4", "10-Q/A", "8-K", "8-K"],
            "items": ["2.02,9.01", "", "", "9.01", "2.02"],
            "primaryDocument": ["a.htm", "b.xml", "c.htm", "d.htm", "e.htm"],
        }}});
        let items = parse_filings(body.to_string().as_bytes(), NOW).unwrap();
        let headlines: Vec<&str> = items.iter().map(|item| item.headline.as_str()).collect();
        assert_eq!(
            headlines,
            [
                "Nvidia (NVDA) 8-K: Results",
                "Nvidia (NVDA) 10-Q/A: Quarterly report",
                "Nvidia (NVDA) 8-K: Exhibits",
            ]
        );
        assert_eq!(items[0].datetime, 1_798_062_114);
        assert_eq!(
            items[0].url,
            "https://www.sec.gov/Archives/edgar/data/1045810/000104581026000009/a.htm"
        );
        assert!(parse_filings(b"<html></html>", NOW).is_err());
        assert!(parse_filings(b"{}", NOW).is_err());
    }

    #[test]
    fn only_the_feed_of_all_companies_is_dropped() {
        let from = |feed_url: &str| NewsItem {
            feed_url: feed_url.to_string(),
            ..NewsItem::default()
        };
        assert!(is_any_company(&from(
            "https://www.sec.gov/cgi-bin/browse-edgar?action=getcurrent&type=8-K&output=atom"
        )));
        assert!(!is_any_company(&from(&expand(LIST)[0])));
        assert!(!is_any_company(&from(
            "https://www.sec.gov/news/pressreleases.rss"
        )));
    }
    #[test]
    fn accounts_are_fetched_once_a_day_and_an_old_copy_beats_none() {
        let folder = std::env::temp_dir().join(format!("rominals-facts-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let body = br#"{"cik": 21344, "entityName": "Test", "facts": {}}"#;
        let now = seconds(SystemTime::now());
        let refused = |_: &str| Err("the SEC answered 403".to_string());

        assert_eq!(
            load_facts(&folder, 21344, now, refused).unwrap_err(),
            "the SEC answered 403"
        );
        let first = load_facts(&folder, 21344, now, |url| {
            assert_eq!(
                url,
                "https://data.sec.gov/api/xbrl/companyfacts/CIK0000021344.json"
            );
            Ok(body.to_vec())
        });
        assert_eq!(first.unwrap().facts.name, "Test");
        // Within a day nothing is asked.
        let again = load_facts(&folder, 21344, now + 3_600, |_| panic!("not needed")).unwrap();
        assert!(again.stale_because.is_none() && again.age_seconds >= 3_500);
        // Later a refusal or an error page leaves the old copy.
        let later = now + 3 * FACTS_KEPT_SECONDS;
        let old = load_facts(&folder, 21344, later, refused).unwrap();
        assert_eq!(old.stale_because.as_deref(), Some("the SEC answered 403"));
        assert!(old.age_seconds > 2 * FACTS_KEPT_SECONDS);
        let old = load_facts(&folder, 21344, later, |_| Ok(b"<html>".to_vec())).unwrap();
        assert!(old.stale_because.is_some());
        assert_eq!(old.facts.name, "Test");
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn known_tickers_have_a_company_number() {
        assert_eq!(company_number("msft"), Some(789019));
        assert_eq!(company_number("KO"), Some(21344));
        assert_eq!(company_number("SPY"), None);
    }
}
