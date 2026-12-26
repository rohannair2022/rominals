//! Keeps the RSS feeds to finance. General news sites mix films, sport and
//! lifestyle into their business feeds, and most don't label their stories, so
//! this goes by the headline, the summary and the link.
//!
//! Phrases are matched as whole words, in lower case and with punctuation as
//! spaces: "S&P" is "s p" and "A.I." is "a i".

use super::news::NewsItem;
use reqwest::Url;

/// Feeds that are checked. The others, such as central banks, filings and the
/// Financial Times, only carry finance.
const GENERAL_SITES: &[&str] = &[
    "fortune.com",
    "bloomberg.com",
    "nytimes.com",
    "theguardian.com",
    "cnbc.com",
];
/// Google News searches are already about finance; its business page is not.
const GOOGLE_BUSINESS: &str = "news.google.com/rss/headlines/section/topic/BUSINESS";

/// Parts of a link that name a section without finance news.
const OTHER_SECTIONS: &[&str] = &[
    "artanddesign",
    "arts",
    "books",
    "crosswords",
    "culture",
    "dining",
    "fashion",
    "film",
    "food",
    "football",
    "gallery",
    "games",
    "lifeandstyle",
    "magazine",
    "movies",
    "music",
    "nyregion",
    "obituaries",
    "podcasts",
    "science",
    "society",
    "sport",
    "sports",
    "stage",
    "style",
    "theater",
    "travel",
    "tv-and-radio",
    "weather",
    "well",
];

/// Subjects to leave out, unless the headline also has a `STRONG` word.
const OTHER_TOPICS: &[&str] = &[
    "movie",
    "movies",
    "film",
    "films",
    "filmmaker",
    "box office",
    "hollywood",
    "nollywood",
    "bollywood",
    "dunesday",
    "avengers",
    "actor",
    "actress",
    "celebrity",
    "celebrities",
    "singer",
    "album",
    "song",
    "songs",
    "concert",
    "rapper",
    "rock band",
    "tv show",
    "television series",
    "netflix series",
    "sitcom",
    "snl",
    "oscars",
    "oscar",
    "grammys",
    "emmys",
    "superhero",
    "superheroes",
    "sports",
    "nba",
    "nfl",
    "nhl",
    "mlb",
    "ncaa",
    "fifa",
    "world cup",
    "super bowl",
    "olympics",
    "football",
    "basketball",
    "baseball",
    "soccer",
    "quarterback",
    "recipe",
    "recipes",
    "royal family",
    "horoscope",
    "fashion week",
    "video game",
    "video games",
    "novel",
    "museum",
    "net worth",
    "divorce",
];

/// Words that make it finance whatever else it is about, as in "Disney shares
/// fall after a weak box office".
const STRONG: &[&str] = &[
    "stock",
    "stocks",
    "share price",
    "shares",
    "earnings",
    "revenue",
    "profit",
    "profits",
    "merger",
    "acquisition",
    "acquire",
    "acquires",
    "takeover",
    "ipo",
    "stake",
    "bid",
    "guidance",
    "forecast",
    "investors",
    "dividend",
    "buyback",
    "antitrust",
    "bankruptcy",
    "bonds",
    "outlook",
    "wall street",
    "hedging",
];

/// A story needs one of these, or a `STRONG` word, in its headline or summary.
const FINANCE: &[&str] = &[
    "market",
    "markets",
    "economy",
    "economic",
    "economist",
    "economists",
    "economies",
    "recession",
    "inflation",
    "gdp",
    "fed",
    "federal reserve",
    "central bank",
    "bank",
    "banks",
    "banking",
    "lender",
    "lenders",
    "interest rate",
    "interest rates",
    "rate hike",
    "rate hikes",
    "rate cut",
    "rate cuts",
    "rates",
    "yield",
    "yields",
    "treasury",
    "treasurys",
    "treasuries",
    "bond",
    "debt",
    "credit",
    "loan",
    "loans",
    "mortgage",
    "mortgages",
    "deficit",
    "tax",
    "taxes",
    "tariff",
    "tariffs",
    "trade",
    "sanctions",
    "export",
    "exports",
    "import",
    "imports",
    "currency",
    "dollar",
    "euro",
    "yen",
    "yuan",
    "pound",
    "bitcoin",
    "crypto",
    "stablecoin",
    "gold",
    "silver",
    "copper",
    "aluminum",
    "oil",
    "crude",
    "opec",
    "gas prices",
    "natural gas",
    "lng",
    "energy",
    "electricity",
    "power grid",
    "electric grid",
    "nuclear power",
    "mining",
    "rare earth",
    "commodity",
    "commodities",
    "grains",
    "soybeans",
    "wheat",
    "corn",
    "invest",
    "investor",
    "investing",
    "investment",
    "investments",
    "fund",
    "funds",
    "etf",
    "hedge fund",
    "private equity",
    "private credit",
    "venture capital",
    "nasdaq",
    "dow",
    "s p",
    "ftse",
    "index",
    "analyst",
    "analysts",
    "valuation",
    "billion",
    "trillion",
    "million",
    "sales",
    "retail",
    "retailer",
    "retailers",
    "retailing",
    "consumer",
    "consumers",
    "shoppers",
    "shopping",
    "spending",
    "prices",
    "price",
    "cost",
    "costs",
    "budget",
    "budgets",
    "wages",
    "wage",
    "paychecks",
    "jobs",
    "job",
    "hiring",
    "layoffs",
    "layoff",
    "unemployment",
    "workers",
    "strike",
    "labor",
    "housing",
    "home sales",
    "real estate",
    "landlord",
    "rent",
    "property",
    "insurance",
    "insurer",
    "insurers",
    "pension",
    "pensions",
    "retirement",
    "retirees",
    "401 k",
    "savings",
    "social security",
    "company",
    "companies",
    "corporate",
    "firm",
    "firms",
    "business",
    "businesses",
    "ceo",
    "c e o s",
    "ceos",
    "executive",
    "executives",
    "startup",
    "startups",
    "start up",
    "industry",
    "manufacturing",
    "manufacturer",
    "factory",
    "automaker",
    "automakers",
    "supply chain",
    "chip",
    "chips",
    "chipmaker",
    "semiconductor",
    "semiconductors",
    "data center",
    "data centers",
    "ai",
    "a i",
    "nvidia",
    "openai",
    "anthropic",
    "microsoft",
    "apple",
    "amazon",
    "google",
    "alphabet",
    "meta",
    "tesla",
    "spacex",
    "amd",
    "intel",
    "tsmc",
    "asml",
    "broadcom",
    "micron",
    "dell",
    "oracle",
    "walmart",
    "target",
    "boeing",
    "airbus",
    "ford",
    "gm",
    "stellantis",
    "volkswagen",
    "airline",
    "airlines",
    "pfizer",
    "astrazeneca",
    "drugmaker",
    "fda",
    "sec",
    "ftc",
    "regulators",
    "regulator",
    "deal",
    "deals",
    "sues",
    "sued",
    "lawsuit",
    "settlement",
    "fraud",
    "jpmorgan",
    "goldman",
    "citigroup",
    "morgan stanley",
    "capital one",
    "berkshire",
    "lisa cook",
    "powell",
    "warsh",
    "kalshi",
    "polymarket",
    "j j",
    "merck",
    "eli lilly",
    "unitedhealth",
    "jensen huang",
    "chains",
    "restaurants",
    "iran",
    "hormuz",
    "solar",
    "electric vehicle",
    "electric vehicles",
    "electric truck",
    "evs",
];

/// Lower case, with single spaces for punctuation and one at each end.
fn normalize(text: &str) -> String {
    let text = text.to_lowercase().replace("’s", "").replace("'s", "");
    let words: Vec<&str> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    format!(" {} ", words.join(" "))
}

fn mentions(text: &str, phrases: &[&str]) -> bool {
    phrases
        .iter()
        .any(|phrase| text.contains(&format!(" {phrase} ")))
}

fn is_general(feed_url: &str) -> bool {
    let host = Url::parse(feed_url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_lowercase))
        .unwrap_or_default();
    feed_url.contains(GOOGLE_BUSINESS)
        || GENERAL_SITES
            .iter()
            .any(|site| host == *site || host.ends_with(&format!(".{site}")))
}

/// Whether a feed's story is about finance.
pub fn is_finance(item: &NewsItem) -> bool {
    if !is_general(&item.feed_url) {
        return true;
    }
    let headline = normalize(&item.headline);
    if mentions(&headline, STRONG) {
        return true;
    }
    let path = Url::parse(&item.url)
        .map(|url| url.path().to_lowercase())
        .unwrap_or_default();
    let (sections, page) = path
        .trim_end_matches('/')
        .rsplit_once('/')
        .unwrap_or_default();
    if sections
        .split('/')
        .any(|section| OTHER_SECTIONS.contains(&section))
        || mentions(&headline, OTHER_TOPICS)
        || mentions(&normalize(page), OTHER_TOPICS)
    {
        return false;
    }
    let summary = normalize(&item.summary);
    mentions(&headline, FINANCE) || mentions(&summary, FINANCE) || mentions(&summary, STRONG)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn story(feed_url: &str, url: &str, headline: &str) -> NewsItem {
        NewsItem {
            headline: headline.to_string(),
            url: url.to_string(),
            feed_url: feed_url.to_string(),
            ..NewsItem::default()
        }
    }

    const BLOOMBERG: &str = "https://feeds.bloomberg.com/markets/news.rss";
    const FORTUNE: &str = "https://fortune.com/feed";
    const NYT: &str = "https://rss.nytimes.com/services/xml/rss/nyt/Business.xml";
    const CNBC: &str = "https://www.cnbc.com/id/10001147/device/rss/rss.html";

    #[test]
    fn other_subjects_are_left_out() {
        for (feed, url, headline) in [
            (BLOOMBERG, "", "What Makes A \"Nollywood\" Film?"),
            (
                BLOOMBERG,
                "",
                "Hiroshima and Nagasaki: The Radiation Secret",
            ),
            (
                FORTUNE,
                "",
                "Clint Eastwood, who turned a $15,000 western into a $4 billion box-office empire, dies",
            ),
            (
                FORTUNE,
                "https://fortune.com/article/reese-witherspoon-net-worth/",
                "Reese Witherspoon is worth $440 million",
            ),
            (
                NYT,
                "https://www.nytimes.com/2026/12/23/travel/hotels-winter.html",
                "5 Hotels Where Prices Are Low",
            ),
            (CNBC, "", "Critics panned ‘Avengers: Doomsday.’"),
        ] {
            assert!(!is_finance(&story(feed, url, headline)), "{headline}");
        }
    }

    #[test]
    fn finance_stories_stay() {
        for (feed, url, headline) in [
            (
                BLOOMBERG,
                "",
                "Gold Slips as US Inflation Print Keeps Fed Hike Bets Alive",
            ),
            (
                FORTUNE,
                "",
                "Americans’ spending grew 6.4% over the past year",
            ),
            (CNBC, "", "Disney shares fall after a weak box office"),
            (CNBC, "", "S&P downgrades Nvidia by one notch"),
            (NYT, "", "A.I. Is Slowing the Hiring of Young Workers"),
            // Feeds that only carry finance are not checked.
            (
                "https://www.ft.com/markets?format=rss",
                "",
                "In tomorrow’s world, what will abide?",
            ),
            (
                "https://www.sec.gov/news/pressreleases.rss",
                "",
                "New Director Named",
            ),
        ] {
            assert!(is_finance(&story(feed, url, headline)), "{headline}");
        }
    }

    #[test]
    fn a_word_in_the_summary_is_enough_but_part_of_a_word_is_not() {
        let mut item = story(CNBC, "", "Mickey returns to Florida");
        assert!(!is_finance(&item));
        item.summary = "It is a goldfish, bankside.".to_string();
        assert!(!is_finance(&item));
        item.summary = "Ticket sales rose.".to_string();
        assert!(is_finance(&item));
    }
}
