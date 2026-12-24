//! Funds that need special care: they rarely have news of their own, so the
//! news of their main holdings is used, and some multiply their index's moves.

use super::google_news::headline_names;

pub struct Fund {
    pub ticker: &'static str,
    /// How many times the day's move of its index it aims for.
    pub leverage: f64,
    /// Main holdings: Yahoo ticker, and the name headlines use. Weights change
    /// too often to keep.
    pub holdings: &'static [(&'static str, &'static str)],
}

/// Holdings as published in the second half of 2026; DRAM's from April.
pub const FUNDS: [Fund; 4] = [
    Fund {
        ticker: "SOXL",
        leverage: 3.0,
        holdings: &[
            ("MU", "Micron"),
            ("AMD", "AMD"),
            ("NVDA", "Nvidia"),
            ("AVGO", "Broadcom"),
            ("MRVL", "Marvell"),
            ("INTC", "Intel"),
            ("AMAT", "Applied Materials"),
            ("LRCX", "Lam Research"),
        ],
    },
    Fund {
        ticker: "TQQQ",
        leverage: 3.0,
        holdings: &[
            ("AAPL", "Apple"),
            ("NVDA", "Nvidia"),
            ("MSFT", "Microsoft"),
            ("GOOGL", "Google"),
            ("AMZN", "Amazon"),
            ("AVGO", "Broadcom"),
            ("MU", "Micron"),
            ("META", "Meta"),
            ("TSLA", "Tesla"),
            ("AMD", "AMD"),
        ],
    },
    Fund {
        ticker: "DRAM",
        leverage: 1.0,
        holdings: &[
            ("MU", "Micron"),
            ("000660.KS", "SK Hynix"),
            ("005930.KS", "Samsung"),
            ("SNDK", "SanDisk"),
        ],
    },
    Fund {
        ticker: "CHPX",
        leverage: 1.0,
        holdings: &[
            ("MU", "Micron"),
            ("TSM", "TSMC"),
            ("NVDA", "Nvidia"),
            ("AVGO", "Broadcom"),
            ("AMD", "AMD"),
            ("ASML", "ASML"),
        ],
    },
];

impl Fund {
    pub fn find(ticker: &str) -> Option<&'static Fund> {
        FUNDS.iter().find(|fund| fund.ticker == ticker)
    }

    /// Whether a headline names one of the holdings.
    pub fn named_in(&self, headline: &str) -> bool {
        self.holdings
            .iter()
            .any(|(ticker, name)| headline_names(headline, ticker, Some(name)))
    }

    /// Google News searches that cover all holdings, two in each.
    pub fn queries(&self) -> Vec<String> {
        self.holdings
            .chunks(2)
            .map(|pair| {
                let names: Vec<String> =
                    pair.iter().map(|(_, name)| format!("\"{name}\"")).collect();
                // Without these words most results are stock tips.
                format!(
                    "({}) (China OR export OR ban OR license OR tariff OR orders OR earnings \
                     OR outlook OR deal OR lawsuit OR probe OR sinks OR soars)",
                    names.join(" OR ")
                )
            })
            .collect()
    }

    pub fn holding_names(&self) -> String {
        let names: Vec<&str> = self.holdings.iter().map(|(_, name)| *name).collect();
        names.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_holding_is_searched_and_recognised() {
        for fund in &FUNDS {
            let queries = fund.queries().join(" ");
            for (_, name) in fund.holdings {
                assert!(queries.contains(&format!("\"{name}\"")), "{name}");
                assert!(
                    fund.named_in(&format!("{name} hit by export ban")),
                    "{name}"
                );
            }
        }
        let dram = Fund::find("DRAM").unwrap();
        assert!(dram.named_in("SK hynix Sinks 6% on 331-0 China Chip Bill"));
        assert!(!dram.named_in("Oil slips on demand worries"));
        assert!(Fund::find("NVDA").is_none());
    }
}
