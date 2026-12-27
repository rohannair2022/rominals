//! The thesis journal: why a stock is worth owning, what should happen and by
//! when, and what would prove it wrong, all written down before the outcome is
//! known.

use chrono::NaiveDate;
use rusqlite::{Connection, params};

pub(crate) const EXAMPLE: &str =
    "THESIS AAPL services keep growing | BY earnings 2027-01-28 | WRONG services under 5%";

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Draft {
    pub(crate) ticker: String,
    pub(crate) thesis: String,
    pub(crate) catalyst: String,
    pub(crate) catalyst_day: Option<NaiveDate>,
    pub(crate) wrong_if: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Thesis {
    pub(crate) id: i64,
    pub(crate) written_at: i64,
    /// The price when it was written; `None` if it wasn't known.
    pub(crate) price: Option<f64>,
    pub(crate) draft: Draft,
    pub(crate) outcome: Option<Outcome>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Outcome {
    pub(crate) text: String,
    pub(crate) at: i64,
    pub(crate) price: Option<f64>,
}

impl Thesis {
    /// Change since it was written, up to its close or to `now`.
    pub(crate) fn change(&self, now: Option<f64>) -> Option<f64> {
        let end = match &self.outcome {
            Some(outcome) => outcome.price,
            None => now,
        }?;
        let start = self.price.filter(|price| *price > 0.0)?;
        Some(end / start - 1.0)
    }
}

/// The first word of `text` in capitals, and the rest.
fn split_word(text: &str) -> (String, &str) {
    let text = text.trim();
    let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    (word.to_uppercase(), rest.trim())
}

/// Reads `THESIS AAPL why | BY what 2027-01-28 | WRONG what would disprove it`.
/// The last part is required: a view nothing can disprove can't be checked.
pub(crate) fn parse_thesis(text: &str) -> Result<Draft, String> {
    let mut parts = text.split('|');
    let (word, rest) = split_word(parts.next().unwrap_or_default());
    if word != "THESIS" {
        return Err("Start with THESIS".into());
    }
    let (ticker, thesis) = split_word(rest);
    let ticker = crate::tui::controls::normalize_ticker(&ticker)
        .ok_or_else(|| format!("Name the stock: {EXAMPLE}"))?;
    if thesis.is_empty() {
        return Err(format!("Say why: {EXAMPLE}"));
    }
    let mut draft = Draft {
        ticker,
        thesis: thesis.to_string(),
        catalyst: String::new(),
        catalyst_day: None,
        wrong_if: String::new(),
    };
    for part in parts {
        match split_word(part) {
            (word, rest) if word == "BY" => {
                let mut words = Vec::new();
                for word in rest.split_whitespace() {
                    match word.parse::<NaiveDate>() {
                        Ok(day) => draft.catalyst_day = Some(day),
                        Err(_) => words.push(word),
                    }
                }
                draft.catalyst = words.join(" ");
            }
            (word, rest) if word == "WRONG" => {
                let (next, after) = split_word(rest);
                draft.wrong_if = if next == "IF" { after } else { rest }.to_string();
            }
            (word, _) if word.is_empty() => {}
            (word, _) => return Err(format!("After | comes BY or WRONG, not {word}")),
        }
    }
    if draft.wrong_if.is_empty() {
        return Err("Add what would prove it wrong: | WRONG services under 5%".into());
    }
    Ok(draft)
}

/// Reads `CLOSE AAPL what happened`.
pub(crate) fn parse_close(text: &str) -> Result<(String, String), String> {
    let (word, rest) = split_word(text);
    let (ticker, outcome) = split_word(rest);
    let ticker = crate::tui::controls::normalize_ticker(&ticker).filter(|_| word == "CLOSE");
    match ticker {
        Some(ticker) if !outcome.is_empty() => Ok((ticker, outcome.to_string())),
        _ => Err("Say what happened: CLOSE AAPL services grew 14%".into()),
    }
}

/// Newest first, open ones before closed ones.
pub(crate) fn load(db: &Connection) -> rusqlite::Result<Vec<Thesis>> {
    db.prepare(
        "SELECT id, ticker, written_at, price, thesis, catalyst, catalyst_day, wrong_if,
                outcome, closed_at, closed_price
         FROM theses ORDER BY outcome IS NOT NULL, written_at DESC, id DESC",
    )?
    .query_map([], |row| {
        let outcome: Option<String> = row.get(8)?;
        Ok(Thesis {
            id: row.get(0)?,
            written_at: row.get(2)?,
            price: row.get(3)?,
            draft: Draft {
                ticker: row.get(1)?,
                thesis: row.get(4)?,
                catalyst: row.get(5)?,
                catalyst_day: row
                    .get::<_, Option<String>>(6)?
                    .and_then(|day| day.parse().ok()),
                wrong_if: row.get(7)?,
            },
            outcome: match outcome {
                Some(text) => Some(Outcome {
                    text,
                    at: row.get::<_, Option<i64>>(9)?.unwrap_or_default(),
                    price: row.get(10)?,
                }),
                None => None,
            },
        })
    })?
    .collect()
}

pub(crate) fn write(
    db: &Connection,
    draft: &Draft,
    price: Option<f64>,
    at: i64,
) -> Result<(), String> {
    db.execute(
        "INSERT INTO theses (ticker, written_at, price, thesis, catalyst, catalyst_day, wrong_if)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            draft.ticker,
            at,
            price,
            draft.thesis,
            draft.catalyst,
            draft.catalyst_day.map(|day| day.to_string()),
            draft.wrong_if
        ],
    )
    .map(|_| ())
    .map_err(|err| err.to_string())
}

/// Records how the newest open thesis on a stock ended. The thesis itself is
/// never changed or removed, so the record stays honest.
pub(crate) fn close(
    db: &Connection,
    ticker: &str,
    outcome: &str,
    price: Option<f64>,
    at: i64,
) -> Result<(), String> {
    let changed = db
        .execute(
            "UPDATE theses SET outcome = ?2, closed_price = ?3, closed_at = ?4
             WHERE id = (SELECT id FROM theses WHERE ticker = ?1 AND outcome IS NULL
                         ORDER BY written_at DESC, id DESC LIMIT 1)",
            params![ticker, outcome, price, at],
        )
        .map_err(|err| err.to_string())?;
    if changed == 0 {
        return Err(format!("There is no open thesis on {ticker}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thesis_needs_a_stock_a_reason_and_a_way_to_be_wrong() {
        let draft = parse_thesis(EXAMPLE).unwrap();
        assert_eq!(draft.ticker, "AAPL");
        assert_eq!(draft.thesis, "services keep growing");
        assert_eq!(draft.catalyst, "earnings");
        assert_eq!(draft.catalyst_day, "2027-01-28".parse().ok());
        assert_eq!(draft.wrong_if, "services under 5%");
        let short = parse_thesis("thesis ry.to Cheap bank | wrong if CET1 under 12%").unwrap();
        assert_eq!(
            (short.ticker.as_str(), short.thesis.as_str()),
            ("RY.TO", "Cheap bank")
        );
        assert_eq!(short.wrong_if, "CET1 under 12%");
        for bad in [
            "THESIS",
            "THESIS AAPL",
            "THESIS AAPL good",
            "THESIS AAPL good | WRONG",
            "THESIS AAPL good | WRONG IF",
            "THESIS AAPL good | MAYBE x | WRONG y",
            "THESIS A!B good | WRONG y",
        ] {
            assert!(parse_thesis(bad).is_err(), "{bad}");
        }
        assert_eq!(
            parse_close("close aapl Grew 14%"),
            Ok(("AAPL".into(), "Grew 14%".into()))
        );
        assert!(parse_close("CLOSE AAPL").is_err());
    }

    #[test]
    fn a_thesis_is_closed_once_and_keeps_what_was_written() {
        let dir = std::env::temp_dir().join(format!("rominals-journal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = crate::db::open(&dir.join("news.db")).unwrap();
        let draft = parse_thesis(EXAMPLE).unwrap();
        write(&db, &draft, Some(100.0), 10).unwrap();
        write(&db, &draft, None, 20).unwrap();
        close(&db, "AAPL", "missed", Some(90.0), 30).unwrap();
        let all = load(&db).unwrap();
        // The open one comes first; the newer one was closed.
        assert_eq!((all[0].written_at, all[1].written_at), (10, 20));
        assert_eq!(all[1].draft, draft);
        assert_eq!(all[1].outcome.as_ref().unwrap().text, "missed");
        assert_eq!(all[1].change(Some(500.0)), None);
        assert!((all[0].change(Some(110.0)).unwrap() - 0.1).abs() < 1e-12);
        close(&db, "AAPL", "hit", Some(120.0), 40).unwrap();
        // Closed: today's price no longer matters.
        let all = load(&db).unwrap();
        let first = all.iter().find(|thesis| thesis.written_at == 10).unwrap();
        assert!((first.change(Some(1.0)).unwrap() - 0.2).abs() < 1e-12);
        assert!(close(&db, "AAPL", "again", None, 50).is_err());
    }
}
