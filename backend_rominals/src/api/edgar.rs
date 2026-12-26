//! SEC filings of the companies in the AI trade, from EDGAR's JSON list for
//! each company. EDGAR's feed of all companies is not used: it is mostly
//! funds, trusts and small companies.

use super::news::NewsItem;
use crate::alerts::significance::ai_company;
use chrono::DateTime;
use reqwest::Url;
use serde_json::Value;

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
}
