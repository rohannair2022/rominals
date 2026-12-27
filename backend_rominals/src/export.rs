//! Saves what is on screen as CSV and JSON files, for a spreadsheet or a
//! script. Nothing leaves the computer.

use crate::api::news_store::state_dir;
use serde_json::{Map, Value, json};
use std::io;
use std::path::{Path, PathBuf};

/// Rows under named columns. A missing value is `Value::Null`: empty in CSV and
/// null in JSON, never zero.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Table {
    pub(crate) name: String,
    pub(crate) columns: Vec<&'static str>,
    pub(crate) rows: Vec<Vec<Value>>,
}

fn csv_cell(value: &Value) -> String {
    let text = match value {
        Value::Null => return String::new(),
        Value::Number(number) => return number.to_string(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    // A spreadsheet runs text that starts like a formula.
    let text = if text.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{text}")
    } else {
        text
    };
    if text.contains(['"', ',', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text
    }
}

impl Table {
    pub(crate) fn csv(&self) -> String {
        let mut out = self.columns.join(",") + "\r\n";
        for row in &self.rows {
            let cells: Vec<String> = row.iter().map(csv_cell).collect();
            out += &(cells.join(",") + "\r\n");
        }
        out
    }

    pub(crate) fn json(&self) -> Value {
        let rows: Vec<Value> = self
            .rows
            .iter()
            .map(|row| {
                let pairs = self.columns.iter().zip(row);
                let object: Map<String, Value> = pairs
                    .map(|(name, value)| (name.to_string(), value.clone()))
                    .collect();
                Value::Object(object)
            })
            .collect();
        json!(rows)
    }
}

/// Letters that are safe in a file name everywhere: `^GSPC` and `RY.TO` are
/// fine tickers but the first is not a fine file name.
fn safe(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Writes each table as `<name>-<stamp>.csv` and `.json`, and gives the folder.
pub(crate) fn save(tables: &[Table], stamp: &str) -> io::Result<PathBuf> {
    save_in(&state_dir().join("exports"), tables, stamp)
}

fn save_in(folder: &Path, tables: &[Table], stamp: &str) -> io::Result<PathBuf> {
    std::fs::create_dir_all(folder)?;
    for table in tables {
        let path = |end| folder.join(format!("{}-{}.{end}", safe(&table.name), safe(stamp)));
        // The mark tells Excel that this is UTF-8.
        std::fs::write(path("csv"), format!("\u{feff}{}", table.csv()))?;
        let text = serde_json::to_string_pretty(&table.json()).map_err(io::Error::other)?;
        std::fs::write(path("json"), text)?;
    }
    Ok(folder.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_hold_every_value_and_no_formula() {
        let table = Table {
            name: "^GSPC/../x".to_string(),
            columns: vec!["text", "number", "missing"],
            rows: vec![
                vec![json!("a, \"b\""), json!(-1.5), Value::Null],
                vec![json!("=HYPERLINK(1)"), json!(0.0), json!("two\nlines")],
            ],
        };
        assert_eq!(
            table.csv(),
            "text,number,missing\r\n\"a, \"\"b\"\"\",-1.5,\r\n'=HYPERLINK(1),0.0,\"two\nlines\"\r\n"
        );
        assert_eq!(table.json()[0]["missing"], Value::Null);
        assert_eq!(table.json()[1]["text"], json!("=HYPERLINK(1)"));
        let folder = std::env::temp_dir().join(format!("rominals-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        save_in(&folder, std::slice::from_ref(&table), "1").unwrap();
        let mut names: Vec<String> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["_GSPC_.._x-1.csv", "_GSPC_.._x-1.json"]);
    }
}
