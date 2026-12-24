//! Every news article seen so far, in SQLite, so that a restart does not
//! report old ones as new.
//!
//! The dashboard and alerts mode can run together. They share this file: each
//! feed is claimed by whichever asks first, and both read new articles here.

use super::edgar::is_any_company;
use super::finance::is_finance;
use super::news::{NewsItem, is_blocked};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Articles from the very first run that are given to the model.
const FIRST_RUN_TO_MODEL: i64 = 20;
const SAME_STORY_SECONDS: i64 = 24 * 60 * 60;
/// Counts a feed as due slightly early, so a timer tick just short of the
/// interval doesn't skip a whole round.
const DUE_SLACK_SECONDS: i64 = 5;
/// First wait after a 403 or 429; doubles each time, up to a day.
const FIRST_BACKOFF_SECONDS: i64 = 15 * 60;
const MAX_BACKOFF_SECONDS: i64 = 24 * 60 * 60;

/// `articles.model`: whether the model still has to score the article.
const MODEL_DONE: i64 = 0;
const MODEL_PENDING: i64 = 1;
/// From the first run: scored, but never sent as an alert.
const MODEL_FIRST_RUN: i64 = 2;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS articles (
    id INTEGER PRIMARY KEY,
    url TEXT NOT NULL,
    headline TEXT NOT NULL,
    summary TEXT NOT NULL,
    source TEXT NOT NULL,
    published_at INTEGER,          -- unix seconds, UTC; NULL when unknown
    feed_url TEXT NOT NULL,
    first_seen_at INTEGER NOT NULL,
    model INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS articles_time
    ON articles (COALESCE(published_at, first_seen_at));
CREATE INDEX IF NOT EXISTS articles_model ON articles (model) WHERE model > 0;
-- Every link that led to an article, including other sites' versions of it.
CREATE TABLE IF NOT EXISTS urls (
    url TEXT PRIMARY KEY,
    article_id INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS feeds (
    url TEXT PRIMARY KEY,
    next_poll_at INTEGER NOT NULL DEFAULT 0,
    refusals INTEGER NOT NULL DEFAULT 0,
    last_success INTEGER,
    etag TEXT,
    last_modified TEXT
) WITHOUT ROWID;
";

/// Where Rominals keeps its files between runs.
pub fn state_dir() -> PathBuf {
    let var = |name: &str| {
        std::env::var(name)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    if let Some(dir) = var("ROMINALS_STATE_DIR") {
        return PathBuf::from(dir);
    }
    var("LOCALAPPDATA")
        .or_else(|| var("XDG_STATE_HOME"))
        .map(PathBuf::from)
        .or_else(|| var("HOME").map(|home| Path::new(&home).join(".local/state")))
        .unwrap_or_else(std::env::temp_dir)
        .join("rominals")
}

/// A feed whose turn it is, with what its server needs to answer "not modified".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DueFeed {
    pub url: String,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

/// One feed's successful answer.
#[derive(Clone, Debug, Default)]
pub struct FeedBatch {
    pub feed_url: String,
    pub items: Vec<NewsItem>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

#[derive(Clone, Debug)]
pub struct PendingArticle {
    pub item: NewsItem,
    /// Part of the first run: score it, but don't send it.
    pub first_run: bool,
}

pub struct NewsStore {
    db: Connection,
}

impl NewsStore {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        if let Some(parent) = path.parent() {
            // Opening the file reports the error if this fails.
            let _ = std::fs::create_dir_all(parent);
        }
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(10))?;
        // Lets one program read while the other writes.
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.execute_batch(SCHEMA)?;
        Ok(Self { db })
    }

    pub fn open_default() -> rusqlite::Result<Self> {
        Self::open(&state_dir().join("news.db"))
    }

    fn write(&mut self) -> rusqlite::Result<Transaction<'_>> {
        self.db
            .transaction_with_behavior(TransactionBehavior::Immediate)
    }

    /// The feeds whose turn it is. They are held for `hold`, so another copy
    /// of Rominals doesn't fetch them as well. `set_next_poll` ends the hold;
    /// if this copy is closed first, they are simply due again after it.
    pub fn claim_due(
        &mut self,
        feeds: &[String],
        hold: Duration,
        now: i64,
    ) -> rusqlite::Result<Vec<DueFeed>> {
        let next = now + hold.as_secs() as i64;
        let tx = self.write()?;
        let mut due = Vec::new();
        for url in feeds {
            tx.execute("INSERT OR IGNORE INTO feeds (url) VALUES (?1)", [url])?;
            let feed = tx
                .query_row(
                    "UPDATE feeds SET next_poll_at = ?2 WHERE url = ?1 AND next_poll_at <= ?3
                     RETURNING etag, last_modified",
                    params![url, next, now + DUE_SLACK_SECONDS],
                    |row| {
                        Ok(DueFeed {
                            url: url.clone(),
                            etag: row.get(0)?,
                            last_modified: row.get(1)?,
                        })
                    },
                )
                .optional()?;
            due.extend(feed);
        }
        tx.commit()?;
        Ok(due)
    }

    /// Sets when these feeds are next due, once they have been asked.
    pub fn set_next_poll(&mut self, feeds: &[String], next: i64) -> rusqlite::Result<()> {
        let tx = self.write()?;
        for url in feeds {
            tx.execute(
                "UPDATE feeds SET next_poll_at = ?2 WHERE url = ?1",
                params![url, next],
            )?;
        }
        tx.commit()
    }

    /// Records a 403 or 429 for these feeds of one site and returns how many
    /// seconds they are left alone.
    pub fn back_off(
        &mut self,
        feeds: &[String],
        retry_after: Option<i64>,
        now: i64,
    ) -> rusqlite::Result<i64> {
        let tx = self.write()?;
        let mut longest = 0;
        for url in feeds {
            let refusals: i64 = tx
                .query_row("SELECT refusals FROM feeds WHERE url = ?1", [url], |row| {
                    row.get(0)
                })
                .optional()?
                .unwrap_or(0);
            let doubled = FIRST_BACKOFF_SECONDS << refusals.clamp(0, 10);
            longest = longest.max(
                doubled
                    .min(MAX_BACKOFF_SECONDS)
                    .max(retry_after.unwrap_or(0)),
            );
        }
        for url in feeds {
            tx.execute(
                "INSERT INTO feeds (url, next_poll_at, refusals) VALUES (?1, ?2, 1)
                 ON CONFLICT (url) DO UPDATE
                 SET next_poll_at = ?2, refusals = refusals + 1",
                params![url, now + longest],
            )?;
        }
        tx.commit()?;
        Ok(longest)
    }

    /// Saves one round of answers and returns how many articles are new.
    ///
    /// Only articles that appear in a feed after its first answer count as
    /// news for the model. The exception is the very first run, which gives
    /// it the newest few.
    pub fn save_feeds(&mut self, batches: &[FeedBatch], now: i64) -> rusqlite::Result<usize> {
        let tx = self.write()?;
        let first_run = !tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM feeds WHERE last_success IS NOT NULL)",
            [],
            |row| row.get::<_, bool>(0),
        )?;
        let mut new = Vec::new();
        for batch in batches {
            let known_feed = tx.query_row(
                "SELECT EXISTS
                     (SELECT 1 FROM feeds WHERE url = ?1 AND last_success IS NOT NULL)",
                [&batch.feed_url],
                |row| row.get::<_, bool>(0),
            )?;
            let model = if known_feed {
                MODEL_PENDING
            } else {
                MODEL_DONE
            };
            new.extend(batch.items.iter().map(|item| (item, model)));
            tx.execute(
                "INSERT INTO feeds (url, last_success, etag, last_modified)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (url) DO UPDATE SET last_success = ?2, refusals = 0,
                 etag = ?3, last_modified = ?4",
                params![batch.feed_url, now, batch.etag, batch.last_modified],
            )?;
        }
        let ids = insert_new(&tx, &new, now)?;
        if first_run && let Some(oldest) = ids.first() {
            tx.execute(
                "UPDATE articles SET model = ?1 WHERE id IN (
                     SELECT id FROM articles WHERE id >= ?2
                     ORDER BY COALESCE(published_at, first_seen_at) DESC LIMIT ?3)",
                params![MODEL_FIRST_RUN, oldest, FIRST_RUN_TO_MODEL],
            )?;
        }
        tx.commit()?;
        Ok(ids.len())
    }

    /// Saves stories from the other scrapers, so the feeds don't repeat them.
    /// With `for_model`, new ones are queued for the model.
    pub fn save_items(
        &mut self,
        items: &[NewsItem],
        for_model: bool,
        now: i64,
    ) -> rusqlite::Result<usize> {
        let model = if for_model { MODEL_PENDING } else { MODEL_DONE };
        let items: Vec<(&NewsItem, i64)> = items.iter().map(|item| (item, model)).collect();
        let tx = self.write()?;
        let ids = insert_new(&tx, &items, now)?;
        tx.commit()?;
        Ok(ids.len())
    }

    /// Takes the oldest article waiting for the model. It is marked as handled
    /// at once, so a crash never sends an alert twice.
    pub fn next_pending(&mut self) -> rusqlite::Result<Option<PendingArticle>> {
        let tx = self.write()?;
        let article = tx
            .query_row(
                &format!(
                    "SELECT {ITEM_COLUMNS}, model FROM articles WHERE model > 0
                     ORDER BY COALESCE(published_at, first_seen_at) LIMIT 1"
                ),
                [],
                |row| {
                    Ok(PendingArticle {
                        item: read_item(row)?,
                        first_run: row.get::<_, i64>(8)? == MODEL_FIRST_RUN,
                    })
                },
            )
            .optional()?;
        if let Some(article) = &article {
            tx.execute(
                "UPDATE articles SET model = ?1 WHERE id = ?2",
                params![MODEL_DONE, article.item.id],
            )?;
        }
        tx.commit()?;
        Ok(article)
    }

    /// The newest articles from the feeds, newest first.
    pub fn latest(&self, limit: i64) -> rusqlite::Result<Vec<NewsItem>> {
        self.feed_items(
            "id > ?1 ORDER BY COALESCE(published_at, first_seen_at) DESC",
            0,
            limit,
        )
    }

    /// Feed articles saved after the one with this id.
    pub fn since(&self, id: i64, limit: i64) -> rusqlite::Result<Vec<NewsItem>> {
        self.feed_items("id > ?1 ORDER BY id DESC", id, limit)
    }

    /// Leaves out stories saved before their site or subject was filtered out.
    fn feed_items(&self, rest: &str, id: i64, limit: i64) -> rusqlite::Result<Vec<NewsItem>> {
        self.db
            .prepare(&format!(
                "SELECT {ITEM_COLUMNS} FROM articles WHERE feed_url <> '' AND {rest}"
            ))?
            .query_map([id], read_item)?
            .filter(|item| {
                !item.as_ref().is_ok_and(|item| {
                    is_blocked(&item.source, &item.url) || is_any_company(item) || !is_finance(item)
                })
            })
            .take(limit.max(0) as usize)
            .collect()
    }

    /// Every article from a stretch of time, whichever source it came from.
    pub fn between(&self, from: i64, until: i64) -> rusqlite::Result<Vec<NewsItem>> {
        self.db
            .prepare(&format!(
                "SELECT {ITEM_COLUMNS} FROM articles WHERE published_at IS NOT NULL
                 AND COALESCE(published_at, first_seen_at) BETWEEN ?1 AND ?2"
            ))?
            .query_map([from, until], read_item)?
            .collect()
    }

    /// Highest article id and number of articles.
    pub fn totals(&self) -> rusqlite::Result<(i64, i64)> {
        self.db.query_row(
            "SELECT COALESCE(MAX(id), 0), COUNT(*) FROM articles",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
    }
}

const ITEM_COLUMNS: &str =
    "id, COALESCE(published_at, 0), headline, summary, source, url, feed_url, first_seen_at";

fn read_item(row: &rusqlite::Row) -> rusqlite::Result<NewsItem> {
    Ok(NewsItem {
        id: row.get(0)?,
        datetime: row.get(1)?,
        headline: row.get(2)?,
        summary: row.get(3)?,
        source: row.get(4)?,
        url: row.get(5)?,
        feed_url: row.get(6)?,
        first_seen_at: row.get(7)?,
        ..NewsItem::default()
    })
}

/// Inserts the items whose link and story are both new. Returns their ids.
fn insert_new(
    tx: &Transaction,
    items: &[(&NewsItem, i64)],
    now: i64,
) -> rusqlite::Result<Vec<i64>> {
    let time_of = |item: &NewsItem| {
        if item.datetime > 0 {
            item.datetime
        } else {
            now
        }
    };
    let mut find = tx.prepare("SELECT 1 FROM urls WHERE url = ?1")?;
    let mut unseen = Vec::new();
    for (item, model) in items {
        let url = clean_url(&item.url);
        if url.is_empty() || !find.exists([&url])? {
            unseen.push((*item, *model, url));
        }
    }
    let Some(earliest) = unseen.iter().map(|(item, ..)| time_of(item)).min() else {
        return Ok(Vec::new());
    };

    struct Known {
        id: i64,
        time: i64,
        words: HashSet<String>,
    }
    let mut known: Vec<Known> = tx
        .prepare(
            "SELECT id, COALESCE(published_at, first_seen_at), headline FROM articles
             WHERE COALESCE(published_at, first_seen_at) >= ?1 AND url NOT LIKE ?2",
        )?
        .query_map(
            params![earliest - SAME_STORY_SECONDS, format!("{SEC_FILINGS}%")],
            |row| {
                Ok(Known {
                    id: row.get(0)?,
                    time: row.get(1)?,
                    words: words(&row.get::<_, String>(2)?),
                })
            },
        )?
        .collect::<rusqlite::Result<_>>()?;

    let mut insert = tx.prepare(
        "INSERT INTO articles
         (url, headline, summary, source, published_at, feed_url, first_seen_at, model)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?;
    let mut remember =
        tx.prepare("INSERT OR IGNORE INTO urls (url, article_id) VALUES (?1, ?2)")?;
    let mut ids = Vec::new();
    for (item, model, url) in unseen {
        // The same link can come twice in one round.
        if !url.is_empty() && find.exists([&url])? {
            continue;
        }
        let time = time_of(item);
        let words = words(&item.headline);
        let filing = url.starts_with(SEC_FILINGS);
        let repeat = known.iter().find(|other| {
            !filing
                && (other.time - time).abs() <= SAME_STORY_SECONDS
                && near_identical(&other.words, &words)
        });
        let id = match repeat {
            Some(other) => other.id,
            None => {
                insert.execute(params![
                    url,
                    item.headline,
                    item.summary,
                    item.source,
                    (item.datetime > 0).then_some(item.datetime),
                    item.feed_url,
                    now,
                    model
                ])?;
                let id = tx.last_insert_rowid();
                ids.push(id);
                if !filing {
                    known.push(Known { id, time, words });
                }
                id
            }
        };
        if !url.is_empty() {
            remember.execute(params![url, id])?;
        }
    }
    Ok(ids)
}

/// Two filings by one company have the same headline but are not repeats.
const SEC_FILINGS: &str = "https://www.sec.gov/Archives/";

/// Removes tracking parameters and nothing else: others can hold the
/// article's id.
pub fn clean_url(url: &str) -> String {
    let url = url.trim();
    let (rest, fragment) = match url.split_once('#') {
        Some((rest, fragment)) => (rest, Some(fragment)),
        None => (url, None),
    };
    let mut cleaned = match rest.split_once('?') {
        None => rest.to_string(),
        Some((path, query)) => {
            let kept: Vec<&str> = query
                .split('&')
                .filter(|pair| {
                    let name = pair.split('=').next().unwrap_or_default();
                    !(name.starts_with("utm_") || [".tsrc", "tsrc", "mod", "oc"].contains(&name))
                })
                .collect();
            if kept.iter().all(|pair| pair.is_empty()) {
                path.to_string()
            } else {
                format!("{path}?{}", kept.join("&"))
            }
        }
    };
    if let Some(fragment) = fragment {
        cleaned.push('#');
        cleaned.push_str(fragment);
    }
    cleaned
}

fn words(headline: &str) -> HashSet<String> {
    headline
        .to_lowercase()
        .replace(['\'', '’'], "")
        .split(|letter: char| !letter.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_string)
        .collect()
}

/// Much stricter than `google_news::same_headline`, because the loser is
/// never shown: nearly all words shared, and every number the same.
fn near_identical(left: &HashSet<String>, right: &HashSet<String>) -> bool {
    let shared = left.intersection(right).count();
    let all = left.len() + right.len() - shared;
    let has_digit = |word: &&String| word.contains(|letter: char| letter.is_ascii_digit());
    all > 0
        && (shared == all || shared >= 4)
        && shared * 100 >= all * 85
        && !left
            .symmetric_difference(right)
            .any(|word| has_digit(&word))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_798_000_000;
    const MINUTES: Duration = Duration::from_secs(300);

    fn item(url: &str, headline: &str, datetime: i64) -> NewsItem {
        NewsItem {
            url: url.to_string(),
            headline: headline.to_string(),
            datetime,
            feed_url: "https://feed".to_string(),
            ..NewsItem::default()
        }
    }

    fn batch(feed: &str, items: Vec<NewsItem>) -> FeedBatch {
        FeedBatch {
            feed_url: feed.to_string(),
            items,
            ..FeedBatch::default()
        }
    }

    fn take_all(store: &mut NewsStore) -> Vec<PendingArticle> {
        std::iter::from_fn(|| store.next_pending().unwrap()).collect()
    }

    fn memory() -> NewsStore {
        NewsStore::open(Path::new(":memory:")).unwrap()
    }

    #[test]
    fn clean_url_strips_only_tracking_parameters() {
        for (raw, cleaned) in [
            (
                "https://a.com/x?utm_source=rss&utm_medium=y",
                "https://a.com/x",
            ),
            ("https://a.com/x?.tsrc=rss", "https://a.com/x"),
            (
                "https://a.com/x?id=7&mod=home&tsrc=1&oc=5",
                "https://a.com/x?id=7",
            ),
            (
                "https://a.com/x?model=3&doc=9&b=%20",
                "https://a.com/x?model=3&doc=9&b=%20",
            ),
            ("https://a.com/x?mod=1#part", "https://a.com/x#part"),
            (" https://a.com/x ", "https://a.com/x"),
        ] {
            assert_eq!(clean_url(raw), cleaned);
        }
    }

    #[test]
    fn urls_that_differ_only_by_id_are_different_articles() {
        let mut store = memory();
        let items = [
            item("https://a.com/story?id=1&mod=rss", "Fed holds rates", NOW),
            item("https://a.com/story?id=2&mod=rss", "Oil price jumps", NOW),
            item(
                "https://a.com/story?id=1&utm_source=x",
                "Fed holds rates steady today",
                NOW,
            ),
        ];
        assert_eq!(store.save_items(&items, false, NOW).unwrap(), 2);
    }

    #[test]
    fn near_identical_headlines_merge_only_within_a_day_and_with_equal_numbers() {
        let mut store = memory();
        let mut save = |url: &str, headline: &str, time: i64| {
            store
                .save_items(&[item(url, headline, time)], false, NOW)
                .unwrap()
        };
        assert_eq!(
            save(
                "https://a.com/1",
                "Nvidia's sales rise 20% on AI demand",
                NOW
            ),
            1
        );
        assert_eq!(
            save(
                "https://b.com/1",
                "Nvidia’s Sales Rise 20% on AI Demand",
                NOW - 50
            ),
            0
        );
        assert_eq!(
            save(
                "https://b.com/2",
                "Nvidia's sales rise 30% on AI demand",
                NOW
            ),
            1
        );
        assert_eq!(
            save(
                "https://b.com/3",
                "Nvidia's sales fall 20% on AI demand",
                NOW
            ),
            1
        );
        let two_days_ago = NOW - 2 * SAME_STORY_SECONDS;
        assert_eq!(
            save(
                "https://b.com/4",
                "Nvidia's sales rise 20% on AI demand",
                two_days_ago
            ),
            1
        );
        // The merged link stays known, whatever its headline becomes.
        assert_eq!(
            save("https://b.com/1", "Completely new headline here", NOW),
            0
        );
    }

    #[test]
    fn filings_with_the_same_headline_stay_apart() {
        let mut store = memory();
        let filing = |number: i64| {
            item(
                &format!("https://www.sec.gov/Archives/edgar/data/{number}.htm"),
                "8-K - APPLE INC (0000320193) (Filer)",
                NOW,
            )
        };
        let saved = store.save_items(&[filing(1), filing(2)], false, NOW);
        assert_eq!(saved.unwrap(), 2);
    }

    #[test]
    fn first_run_saves_everything_but_gives_the_model_twenty() {
        let mut store = memory();
        let items = (0..50)
            .map(|n| {
                item(
                    &format!("https://a.com/{n}"),
                    &format!("Story {n}"),
                    NOW - n,
                )
            })
            .collect();
        assert_eq!(store.save_feeds(&[batch("f1", items)], NOW).unwrap(), 50);
        let pending = take_all(&mut store);
        assert_eq!(pending.len(), 20);
        assert!(pending.iter().all(|article| article.first_run));
        assert_eq!(pending.last().unwrap().item.headline, "Story 0");
        assert!(take_all(&mut store).is_empty());

        // A feed that answers for the first time later is old news too.
        let late = vec![item("https://b.com/1", "Late feed", NOW)];
        assert_eq!(store.save_feeds(&[batch("f2", late)], NOW).unwrap(), 1);
        assert!(take_all(&mut store).is_empty());

        let fresh = vec![item("https://a.com/new", "Fresh story", NOW)];
        assert_eq!(store.save_feeds(&[batch("f1", fresh)], NOW).unwrap(), 1);
        let pending = take_all(&mut store);
        assert_eq!(pending.len(), 1);
        assert!(!pending[0].first_run);
    }

    #[test]
    fn a_restart_does_not_report_saved_articles_as_new() {
        let dir = std::env::temp_dir().join(format!("rominals-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("news.db");
        let round = || {
            vec![batch(
                "f",
                vec![
                    item("https://a.com/1?utm_source=rss", "Dated story", NOW - 60),
                    item("https://a.com/2", "Undated story", 0),
                ],
            )]
        };
        let mut store = NewsStore::open(&path).unwrap();
        assert_eq!(store.save_feeds(&round(), NOW).unwrap(), 2);
        take_all(&mut store);
        drop(store);

        let mut store = NewsStore::open(&path).unwrap();
        assert_eq!(store.save_feeds(&round(), NOW + 999).unwrap(), 0);
        assert!(take_all(&mut store).is_empty());
        let saved = store.latest(10).unwrap();
        assert_eq!(saved[0].headline, "Undated story");
        assert_eq!((saved[0].datetime, saved[0].first_seen_at), (0, NOW));
        assert_eq!(saved[1].url, "https://a.com/1");
        assert_eq!(store.totals().unwrap(), (2, 2));
        assert_eq!(store.since(1, 10).unwrap().len(), 1);
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn feeds_are_claimed_once_per_interval() {
        let mut store = memory();
        let feeds = ["a".to_string(), "b".to_string()];
        assert_eq!(store.claim_due(&feeds, MINUTES, NOW).unwrap().len(), 2);
        assert!(
            store
                .claim_due(&feeds, MINUTES, NOW + 60)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store.claim_due(&feeds, MINUTES, NOW + 300).unwrap().len(),
            2
        );
    }

    #[test]
    fn blocked_stories_already_saved_are_not_shown() {
        let mut store = memory();
        let blocked = NewsItem {
            source: "Seeking Alpha".to_string(),
            ..item("https://news.google.com/1", "Buy this stock", NOW)
        };
        let kept = item("https://a.com/1", "Fed holds rates", NOW - 60);
        store.save_items(&[blocked, kept], false, NOW).unwrap();
        for items in [store.latest(1).unwrap(), store.since(0, 1).unwrap()] {
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].headline, "Fed holds rates");
        }
    }

    #[test]
    fn refusals_wait_longer_each_time_until_a_success() {
        let mut store = memory();
        let feeds = ["a".to_string()];
        store.claim_due(&feeds, MINUTES, NOW).unwrap();
        assert_eq!(store.back_off(&feeds, None, NOW).unwrap(), 900);
        assert!(
            store
                .claim_due(&feeds, MINUTES, NOW + 600)
                .unwrap()
                .is_empty()
        );
        assert_eq!(store.back_off(&feeds, None, NOW).unwrap(), 1800);
        assert_eq!(store.back_off(&feeds, Some(7200), NOW).unwrap(), 7200);
        store.save_feeds(&[batch("a", Vec::new())], NOW).unwrap();
        assert_eq!(store.back_off(&feeds, None, NOW).unwrap(), 900);
    }
}
