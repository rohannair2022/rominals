//! What a fact says, worked out by code: which way something went, what it is
//! above or below, over what time, in what unit and for which ticker. The
//! model sees these as labels, and `contradictions` finds text that says the
//! opposite.
//!
//! The check reads words by rules, not by meaning. When a sentence can't be
//! tied to a claim it passes: leaving out good points empties the summary.

use std::fmt::Write;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Way {
    Up,
    Down,
    Flat,
}

impl Way {
    /// By the value as it is shown, so that -0.00% counts as flat.
    pub(crate) fn of(change: f64) -> Self {
        match change {
            change if change > 0.0 => Self::Up,
            change if change < 0.0 => Self::Down,
            _ => Self::Flat,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
            Self::Flat => "flat",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Side {
    Above,
    Below,
    InLine,
}

impl Side {
    pub(crate) fn of(difference: f64) -> Self {
        match Way::of(difference) {
            Way::Up => Self::Above,
            Way::Down => Self::Below,
            Way::Flat => Self::InLine,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Above => "above",
            Self::Below => "below",
            Self::InLine => "in line with",
        }
    }

    fn turned(self) -> Self {
        match self {
            Self::Above => Self::Below,
            Self::Below => Self::Above,
            Self::InLine => Self::InLine,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unit {
    Percent,
    /// Percentage points.
    Points,
    Dollars,
    Times,
}

impl Unit {
    fn name(self) -> &'static str {
        match self {
            Self::Percent => "percent",
            Self::Points => "percentage points",
            Self::Dollars => "dollars",
            Self::Times => "times",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Period {
    Day,
    Week,
    Month,
    Quarter,
    Half,
    Year,
}

impl Period {
    fn name(self) -> &'static str {
        match self {
            Self::Day => "1 day",
            Self::Week => "1 week",
            Self::Month => "1 month",
            Self::Quarter => "3 months",
            Self::Half => "6 months",
            Self::Year => "1 year",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Compare {
    side: Side,
    /// What it is compared with, for the label.
    with: String,
    /// The words and numbers that name it in a sentence.
    words: Vec<String>,
    values: Vec<f64>,
}

/// One statement of a fact. Only what is set gets checked.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Claim {
    /// For the label, such as `revenue`.
    name: String,
    /// The words that name it in a sentence.
    words: Vec<String>,
    /// Its numbers, as the fact shows them and without signs.
    values: Vec<f64>,
    way: Option<Way>,
    /// Too small a change to object to "unchanged".
    slight: bool,
    /// Whether the value itself, not a change in it, is below zero.
    negative: Option<bool>,
    compare: Option<Compare>,
    unit: Option<Unit>,
    period: Option<Period>,
    /// The ticker it is about.
    ticker: Option<String>,
    /// The conclusion, in plain words.
    so: Option<String>,
    /// Phrases that say the opposite of the conclusion.
    never: Vec<String>,
}

fn owned(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| word.to_string()).collect()
}

pub(crate) const SHARES: &[&str] = &["shares", "share", "stock", "price"];
pub(crate) const MARKET: &[&str] = &["spy", "market", "s&p", "benchmark"];

impl Claim {
    pub(crate) fn new(name: &str, words: &[&str]) -> Self {
        Self {
            name: name.to_string(),
            words: owned(words),
            ..Self::default()
        }
    }

    /// The numbers in `shown`, which is how the fact writes them.
    pub(crate) fn value(mut self, shown: &str) -> Self {
        let found = tokens(shown);
        self.values
            .extend(found.iter().filter_map(|token| Some(token.number?.value)));
        self
    }

    pub(crate) fn way(mut self, way: Way) -> Self {
        self.way = Some(way);
        self
    }

    pub(crate) fn slight(mut self, slight: bool) -> Self {
        self.slight = slight;
        self
    }

    pub(crate) fn negative(mut self, negative: bool) -> Self {
        self.negative = Some(negative);
        self
    }

    /// `words` can hold numbers too, such as the level of an average.
    pub(crate) fn than(mut self, side: Side, with: &str, words: &[&str]) -> Self {
        let number = |word: &&str| tokens(word).first().and_then(|token| token.number);
        self.compare = Some(Compare {
            side,
            with: with.to_string(),
            values: words
                .iter()
                .filter_map(number)
                .map(|found| found.value)
                .collect(),
            words: words
                .iter()
                .filter(|word| number(word).is_none())
                .map(|word| word.to_string())
                .collect(),
        });
        self
    }

    pub(crate) fn unit(mut self, unit: Unit) -> Self {
        self.unit = Some(unit);
        self
    }

    pub(crate) fn over(mut self, period: Period) -> Self {
        self.period = Some(period);
        self
    }

    pub(crate) fn ticker(mut self, ticker: &str) -> Self {
        self.ticker = Some(ticker.to_uppercase());
        self
    }

    /// The conclusion, and phrases that would say the opposite.
    pub(crate) fn so(mut self, conclusion: &str, never: &[&str]) -> Self {
        self.so = Some(conclusion.to_string());
        self.never = owned(never);
        self
    }

    fn label(&self) -> String {
        let mut parts = Vec::new();
        if let Some(way) = self.way {
            parts.push(way.name().to_string());
        }
        if self.negative == Some(true) {
            parts.push("below zero".to_string());
        }
        if let Some(compare) = &self.compare {
            parts.push(format!("{} {}", compare.side.name(), compare.with));
        }
        if let Some(period) = self.period {
            parts.push(format!("over {}", period.name()));
        }
        if let Some(unit) = self.unit {
            parts.push(format!("in {}", unit.name()));
        }
        let name = match &self.ticker {
            Some(ticker) if !self.name.eq_ignore_ascii_case(ticker) => {
                format!("{ticker} {}", self.name)
            }
            _ => self.name.clone(),
        };
        let mut label = if parts.is_empty() {
            String::new()
        } else {
            format!("{name} {}", parts.join(", "))
        };
        if let Some(so) = &self.so {
            let start = if label.is_empty() { "" } else { "; " };
            let _ = write!(label, "{start}so {so}");
        }
        label
    }
}

/// Whether a text names what one of the claims is about, in any of its words:
/// "sales" for revenue.
pub(crate) fn names_one(text: &str, claims: &[Claim]) -> bool {
    tokens(text)
        .iter()
        .any(|token| claims.iter().any(|claim| claim.words.contains(&token.low)))
}

/// ` (CHECKED: AAPL shares down, over 3 months, in percent)`, or nothing.
pub(crate) fn labels(claims: &[Claim]) -> String {
    let found: Vec<String> = claims
        .iter()
        .map(Claim::label)
        .filter(|label| !label.is_empty())
        .collect();
    if found.is_empty() {
        String::new()
    } else {
        format!(" (CHECKED: {})", found.join("; "))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Number {
    value: f64,
    minus: bool,
    plus: bool,
    unit: Option<Unit>,
    /// `k`, `m`, `b` or `t`.
    scale: Option<char>,
}

#[derive(Clone, Debug)]
struct Token {
    raw: String,
    /// In lower case, without a possessive `'s`.
    low: String,
    number: Option<Number>,
    possessive: bool,
    /// A clause ends here, or only a comma does.
    ends: bool,
    comma: bool,
}

fn scale_of(word: &str) -> Option<char> {
    Some(match word {
        "thousand" | "k" => 'k',
        "million" | "mn" | "m" => 'm',
        "billion" | "bn" | "b" => 'b',
        "trillion" | "tn" | "t" => 't',
        _ => return None,
    })
}

/// `-$9.5bn` or `15.06%`. `200-day` and `3-5%` are words here.
fn number_of(word: &str) -> Option<Number> {
    let minus = word.starts_with(['-', '−']);
    let plus = word.starts_with('+');
    let rest = word.trim_start_matches(['-', '−', '+']);
    let dollars = rest.starts_with('$');
    let rest = rest.trim_start_matches('$');
    let minus = minus || rest.starts_with('-');
    let rest = rest.trim_start_matches('-');
    let end = rest
        .find(|letter: char| !matches!(letter, '0'..='9' | '.' | ','))
        .unwrap_or(rest.len());
    let (digits, suffix) = rest.split_at(end);
    let value = digits.replace(',', "").parse().ok()?;
    let scale = scale_of(suffix);
    let unit = match suffix {
        _ if dollars => Some(Unit::Dollars),
        "%" => Some(Unit::Percent),
        "x" => Some(Unit::Times),
        "" => None,
        _ if scale.is_some() => None,
        _ => return None,
    };
    Some(Number {
        value,
        minus,
        plus,
        unit,
        scale,
    })
}

fn tokens(text: &str) -> Vec<Token> {
    let text = text.replace('’', "'").replace("S&P 500", "S&P");
    let mut found: Vec<Token> = Vec::new();
    for piece in text.split(|letter: char| {
        letter.is_whitespace() || matches!(letter, '(' | ')' | '"' | '“' | '”' | '/' | '*')
    }) {
        let word = piece.trim_end_matches([',', '.', ';', ':', '!', '?', '\'']);
        let tail = &piece[word.len()..];
        let ends = tail.contains(['.', ';', ':', '!', '?']);
        let comma = tail.contains(',');
        let word = word.trim_start_matches(['\'', '~']);
        if word.is_empty() || matches!(word, "-" | "–" | "—") {
            if let Some(last) = found.last_mut() {
                last.ends |= ends || !word.is_empty();
                last.comma |= comma;
            }
            continue;
        }
        let low = word.to_lowercase();
        // The unit can be a word of its own.
        if let Some(last) = found.last_mut().filter(|last| !last.ends && !last.comma)
            && let Some(number) = &mut last.number
        {
            let unit = match low.as_str() {
                "percent" | "pct" => Some(Unit::Percent),
                "percentage" | "points" | "point" => Some(Unit::Points),
                "dollars" => Some(Unit::Dollars),
                "times" => Some(Unit::Times),
                _ => None,
            };
            let scale = scale_of(&low).filter(|_| low.len() > 1);
            if (unit.is_some() && number.unit.is_none()) || low == "points" || scale.is_some() {
                number.unit = unit.or(number.unit);
                number.scale = scale.or(number.scale);
                last.ends = ends;
                last.comma = comma;
                continue;
            }
        }
        let bare = low.strip_suffix("'s");
        found.push(Token {
            raw: word.to_string(),
            number: number_of(&low),
            possessive: bare.is_some() || low.ends_with("s'"),
            low: bare.unwrap_or(&low).to_string(),
            ends,
            comma,
        });
    }
    found
}

/// Words that start a side remark, which a comma ends.
const ASIDES: [&str; 7] = [
    "despite",
    "after",
    "before",
    "following",
    "although",
    "though",
    "while",
];

fn clauses(text: &str) -> Vec<Vec<Token>> {
    const JOINTS: [&str; 7] = ["whereas", "but", "yet", "and", "as", "since", "because"];
    let mut found = Vec::new();
    let mut clause: Vec<Token> = Vec::new();
    let all = tokens(text);
    for (at, token) in all.iter().enumerate() {
        // "Above the 50-day and 200-day averages" is one comparison.
        let list = token.low == "and"
            && all[at + 1..]
                .iter()
                .take(2)
                .any(|next| next.low.ends_with("-day"));
        let joint =
            !list && JOINTS.contains(&token.low.as_str()) || ASIDES.contains(&token.low.as_str());
        if joint && !clause.is_empty() {
            found.push(std::mem::take(&mut clause));
        }
        let aside = clause
            .first()
            .is_some_and(|first| ASIDES.contains(&first.low.as_str()));
        let ends = token.ends || (token.comma && aside);
        clause.push(token.clone());
        if ends {
            found.push(std::mem::take(&mut clause));
        }
    }
    if !clause.is_empty() {
        found.push(clause);
    }
    found
}

#[derive(Clone, Copy, PartialEq)]
enum Form {
    /// `rose`, `is up`
    Verb,
    /// `falling`
    Ing,
    /// `a drop`
    Noun,
    /// `higher`
    Than,
}

fn way_of(clause: &[Token], at: usize) -> Option<(Way, Form)> {
    let word = clause[at].low.as_str();
    let next = |step: usize| clause.get(at + step);
    let before = at.checked_sub(1).map(|at| clause[at].low.as_str());
    // "Did not fall", "continues to rise".
    let is_verb = before.is_some_and(|word| {
        matches!(word, "to" | "not" | "did" | "does" | "do" | "never") || word.ends_with("n't")
    });
    let noun = if is_verb { Form::Verb } else { Form::Noun };
    Some(match word {
        "grow" | "rose" | "risen" | "rises" | "grew" | "grown" | "grows" | "gained" | "climbed"
        | "climbs" | "jumped" | "jumps" | "surged" | "surges" | "increased" | "increases"
        | "soared" | "soars" | "advanced" | "rallied" | "expanded" => (Way::Up, Form::Verb),
        "shrink" | "slumped" | "dipped" | "crashed" | "retreated" | "fell" | "fallen" | "falls"
        | "dropped" | "drops" | "declined" | "declines" | "shrank" | "shrunk" | "shrinks"
        | "decreased" | "decreases" | "slid" | "slides" | "tumbled" | "tumbles" | "plunged"
        | "plunges" | "shed" | "sheds" | "eased" | "eases" | "sank" | "sinks" | "slipped"
        | "slips" | "contracted" => (Way::Down, Form::Verb),
        // "Lost money" is not a change.
        "lost" | "loses" if next(1).is_some_and(|next| next.number.is_some()) => {
            (Way::Down, Form::Verb)
        }
        "rising" | "growing" | "gaining" | "climbing" | "increasing" | "surging" => {
            (Way::Up, Form::Ing)
        }
        "falling" | "dropping" | "declining" | "shrinking" | "decreasing" | "sliding"
        | "sinking" => (Way::Down, Form::Ing),
        "rise" | "gain" | "increase" | "jump" | "growth" | "climb" | "surge" => (Way::Up, noun),
        "fall" | "drop" | "decline" | "decrease" | "slide" | "slump" | "plunge" => {
            (Way::Down, noun)
        }
        "higher" if next(1).is_none_or(|next| next.low != "than") => (Way::Up, Form::Than),
        "lower" if next(1).is_none_or(|next| next.low != "than") => (Way::Down, Form::Than),
        "up" | "down" => {
            let to_number = next(1).is_some_and(|next| next.number.is_some())
                || (next(1)
                    .is_some_and(|next| matches!(next.low.as_str(), "by" | "about" | "from")));
            let either = next(1).is_some_and(|next| next.low == "or");
            let moved = before.is_some_and(|word| {
                matches!(
                    word,
                    "is" | "are"
                        | "was"
                        | "were"
                        | "went"
                        | "gone"
                        | "moved"
                        | "trend"
                        | "trending"
                        | "trends"
                        | "still"
                )
            });
            let part = before.is_some_and(|word| matches!(word, "add" | "adds" | "or" | "to"));
            if either || part || !(to_number || moved) {
                return None;
            }
            let way = if word == "up" { Way::Up } else { Way::Down };
            (way, Form::Verb)
        }
        "unchanged" | "flat" | "steady" => (Way::Flat, Form::Verb),
        _ => return None,
    })
}

/// Whether the words before `at` turn its meaning around.
fn negated(clause: &[Token], at: usize) -> bool {
    let word = |back: usize| Some(clause[at.checked_sub(back)?].low.as_str());
    let mut turns = 0;
    for back in 1..=3 {
        let Some(found) = word(back) else { break };
        let only = matches!(
            clause.get(at - back + 1).map(|next| next.low.as_str()),
            Some("only" | "just")
        );
        let turn = match found {
            "not" | "never" | "cannot" => !only,
            found if found.ends_with("n't") => !only,
            "no" => back <= 2,
            // "Neither overbought nor oversold" is one no for both.
            "neither" => !(1..back).any(|nearer| word(nearer) == Some("nor")),
            "nor" | "without" | "hardly" | "failed" | "fails" | "stopped" | "stops" | "avoid"
            | "avoided" => true,
            // "Far from overbought", "rather than falling".
            "far" => word(back - 1) == Some("from"),
            "rather" | "instead" => true,
            _ => false,
        };
        turns += usize::from(turn);
    }
    turns % 2 == 1
}

/// Whether this part only says what could or should happen.
fn supposed(words: &[Token]) -> bool {
    words.iter().any(|token| {
        matches!(
            token.low.as_str(),
            "would"
                | "could"
                | "might"
                | "may"
                | "should"
                | "will"
                | "can"
                | "must"
                | "if"
                | "unless"
                | "until"
                | "once"
                | "need"
                | "needs"
                | "needed"
                | "risk"
                | "watch"
                | "whether"
                | "likely"
                | "expect"
                | "expects"
                | "reclaim"
                | "break"
                | "breaks"
                | "potential"
                | "possible"
                | "any"
                | "when"
        )
    })
}

/// How a word compares: its side, and the words it takes.
fn side_of(clause: &[Token], at: usize) -> Option<(Side, usize)> {
    let next = |step: usize| clause.get(at + step).map(|token| token.low.as_str());
    Some(match clause[at].low.as_str() {
        "above" | "over" | "beat" | "beaten" | "beats" | "beating" | "topped" | "tops"
        | "exceeds" | "exceeded" | "outperformed" | "outperforms" | "outperforming"
        | "outpaced" => (Side::Above, 1),
        "below" | "beneath" | "under" | "lagged" | "lags" | "lagging" | "trailed" | "trails"
        | "trailing" | "underperformed" | "underperforms" | "underperforming" | "missed"
        | "misses" | "behind" => (Side::Below, 1),
        "ahead" if next(1) == Some("of") => (Side::Above, 2),
        "higher" | "better" | "stronger" if next(1) == Some("than") => (Side::Above, 2),
        "lower" | "worse" | "weaker" if next(1) == Some("than") => (Side::Below, 2),
        _ => return None,
    })
}

/// The lengths of time a clause names.
fn periods(clause: &[Token]) -> Vec<Period> {
    let mut found = Vec::new();
    for (at, token) in clause.iter().enumerate() {
        let before = at.checked_sub(1).map(|at| &clause[at]);
        let count = before.and_then(|token| match token.low.as_str() {
            "two" => Some(2.0),
            "three" => Some(3.0),
            "four" => Some(4.0),
            "six" => Some(6.0),
            "twelve" => Some(12.0),
            _ => Some(token.number?.value),
        });
        let next = before.is_some_and(|token| matches!(token.low.as_str(), "next" | "coming"));
        let months = |count: f64| match count as i64 {
            1 => Some(Period::Month),
            3 => Some(Period::Quarter),
            6 => Some(Period::Half),
            12 => Some(Period::Year),
            _ => None,
        };
        let period = match token.low.as_str() {
            _ if next || token.possessive => None,
            "today" | "daily" | "yesterday" => Some(Period::Day),
            "day" if count.is_none() => Some(Period::Day),
            "days" => match count.unwrap_or(0.0) as i64 {
                7 => Some(Period::Week),
                30 => Some(Period::Month),
                90 => Some(Period::Quarter),
                180 => Some(Period::Half),
                365 => Some(Period::Year),
                _ => None,
            },
            "week" | "weekly" => Some(Period::Week),
            "month" | "monthly" | "1-month" => Some(Period::Month),
            "months" => count.and_then(months),
            "quarter" | "quarterly" | "3-month" | "three-month" => Some(Period::Quarter),
            "6-month" | "six-month" => Some(Period::Half),
            "year" | "yearly" | "annual" | "annually" | "fiscal" | "12-month" => Some(Period::Year),
            _ => None,
        };
        found.extend(period);
    }
    found
}

/// Everything a sentence is checked against.
pub(crate) struct Basis<'a> {
    pub(crate) claims: Vec<&'a Claim>,
    /// The facts in words. Numbers must keep the unit they have here.
    pub(crate) text: &'a str,
    /// Every fact there is, for the names of other companies.
    pub(crate) known: &'a str,
    /// The company's name and ticker.
    pub(crate) subject: &'a str,
}

/// Where `text` says something else than the claims, in words.
pub(crate) fn contradictions(text: &str, basis: &Basis) -> Vec<String> {
    let mut found = wrong_units(text, basis.text);

    for clause in clauses(text) {
        let clause = Clause {
            words: &clause,
            basis,
        };
        clause.directions(&mut found);
        clause.signs(&mut found);
        clause.sides(&mut found);
        clause.periods(&mut found);
        clause.tickers(&mut found);
        clause.conclusions(&mut found);
    }
    found.dedup();
    found
}

fn wrong_units(text: &str, facts: &str) -> Vec<String> {
    let known: Vec<Number> = facts
        .lines()
        .flat_map(tokens)
        .filter_map(|token| token.number)
        .collect();
    let words = tokens(text);
    let mut found = Vec::new();
    for token in &words {
        let Some(number) = token.number else { continue };
        let mut same = known
            .iter()
            .filter(|fact| (fact.value - number.value).abs() < 1e-9)
            .peekable();
        if same.peek().is_none() {
            continue;
        }
        let fits = same.any(|fact| {
            let unit = match (fact.unit, number.unit) {
                (_, None) => true,
                (None, Some(unit)) => unit != Unit::Percent,
                (Some(Unit::Percent), Some(Unit::Points)) => true,
                (Some(fact), Some(unit)) => fact == unit,
            };
            // "Between 1.2 and 1.5 billion" names the size once.
            let scale = match (fact.scale, number.scale) {
                (Some(fact), None) => {
                    number.unit.is_none()
                        || words
                            .iter()
                            .any(|other| other.number.is_some_and(|n| n.scale == Some(fact)))
                }
                (fact, scale) => fact == scale,
            };
            unit && scale
        });
        if !fits {
            found.push(format!("wrong unit for {}", token.raw));
        }
    }
    found
}

struct Clause<'a> {
    words: &'a [Token],
    basis: &'a Basis<'a>,
}

impl<'a> Clause<'a> {
    fn with_value(&self, at: usize) -> Vec<&'a Claim> {
        let Some(number) = self.words.get(at).and_then(|token| token.number) else {
            return Vec::new();
        };
        self.basis
            .claims
            .iter()
            .copied()
            .filter(|claim| {
                claim
                    .values
                    .iter()
                    .any(|value| (value - number.value).abs() < 1e-9)
            })
            .collect()
    }

    fn named(&self, at: usize) -> Vec<&'a Claim> {
        let Some(token) = self.words.get(at) else {
            return Vec::new();
        };
        self.basis
            .claims
            .iter()
            .copied()
            .filter(|claim| claim.words.contains(&token.low))
            .collect()
    }

    /// The number that a word about a change goes with.
    fn number_for(&self, at: usize, form: Form) -> Option<usize> {
        let is_number = |at: usize| self.words.get(at).is_some_and(|t| t.number.is_some());
        let before = at.checked_sub(1).filter(|at| is_number(*at));
        if form != Form::Verb && before.is_some() {
            return before;
        }
        for next in at + 1..=at + 5 {
            if is_number(next) {
                return Some(next);
            }
            if next >= self.words.len()
                || self.words[next - 1].comma
                || way_of(self.words, next).is_some()
                || side_of(self.words, next).is_some_and(|(_, _)| self.words[next].low != "over")
            {
                break;
            }
        }
        None
    }

    fn directions(&self, found: &mut Vec<String>) {
        for at in 0..self.words.len() {
            let Some((way, form)) = way_of(self.words, at) else {
                continue;
            };
            let mut claims: Vec<&Claim> = Vec::new();
            if let Some(number) = self.number_for(at, form)
                && !supposed(&self.words[..at])
            {
                claims = self.with_value(number);
                // "Risen 16% from the high" can't be when it is below the high.
                let from = self
                    .words
                    .get(number + 1)
                    .is_some_and(|next| next.low == "from");
                let sides: Vec<Side> = claims
                    .iter()
                    .filter_map(|claim| Some(claim.compare.as_ref()?.side))
                    .collect();
                let turned = if way == Way::Up {
                    Side::Below
                } else {
                    Side::Above
                };
                if from
                    && claims.iter().all(|claim| claim.way.is_none())
                    && !sides.is_empty()
                    && sides.iter().all(|side| *side == turned)
                {
                    found.push(format!("wrong direction: {}", self.words[at].raw));
                    continue;
                }
                claims.retain(|claim| claim.way.is_some());
                const MEASURES: [&str; 12] = [
                    "revenue",
                    "revenues",
                    "sales",
                    "profit",
                    "profits",
                    "earnings",
                    "margin",
                    "margins",
                    "debt",
                    "cash",
                    "yield",
                    "unemployment",
                ];
                let subject = self.words[..at]
                    .iter()
                    .rev()
                    .take(3)
                    .find(|word| MEASURES.contains(&word.low.as_str()));
                if form == Form::Verb
                    && let Some(subject) = subject
                    && !claims.is_empty()
                    && !claims
                        .iter()
                        .any(|claim| claim.words.contains(&subject.low))
                {
                    found.push(format!("wrong measure: {}", subject.raw));
                    continue;
                }
                // "Growth of -3%" is a fall.
                if form == Form::Noun && self.words[number].number.is_some_and(|n| n.minus) {
                    continue;
                }
            }
            if claims.is_empty() && !supposed(self.words) {
                claims = self.subject_of(at, form);
            }
            if claims.is_empty() {
                continue;
            }
            let not = negated(self.words, at);
            let fits = claims.iter().any(|claim| {
                let same = claim.way == Some(way) || (way == Way::Flat && claim.slight);
                same != not
            });
            if !fits {
                found.push(format!("wrong direction: {}", self.words[at].raw));
            }
        }
    }

    /// The claims about what a word like `fell` or `falling` describes.
    fn subject_of(&self, at: usize, form: Form) -> Vec<&'a Claim> {
        /// Things that move too, and that no claim may be about.
        const OTHERS: [&str; 24] = [
            "earnings",
            "profit",
            "profits",
            "margin",
            "margins",
            "debt",
            "cash",
            "sector",
            "market",
            "sales",
            "revenue",
            "yields",
            "yield",
            "demand",
            "costs",
            "analysts",
            "insiders",
            "rsi",
            "volume",
            "target",
            "targets",
            "estimates",
            "growth",
            "momentum",
        ];
        let after = |from: usize, to: usize| {
            (from..=to)
                .map(|at| self.named(at))
                .find(|claims| !claims.is_empty())
        };
        let mut claims = match form {
            Form::Ing | Form::Than => after(at + 1, at + 1).unwrap_or_default(),
            Form::Noun => {
                let of = self
                    .words
                    .get(at + 1)
                    .is_some_and(|next| matches!(next.low.as_str(), "in" | "of"));
                return if of && self.words[at].low != "growth" {
                    self.moving(after(at + 2, at + 4).unwrap_or_default())
                } else {
                    Vec::new()
                };
            }
            Form::Verb => Vec::new(),
        };
        let aside = self
            .words
            .first()
            .is_some_and(|first| ASIDES.contains(&first.low.as_str()) && first.low != "while");
        if claims.is_empty() && form != Form::Than && !(form == Form::Ing && aside) {
            for back in (0..at).rev() {
                claims = self.named(back);
                if !claims.is_empty() || OTHERS.contains(&self.words[back].low.as_str()) {
                    break;
                }
            }
        }
        self.moving(claims)
    }

    /// Those with a direction, over the time the clause names. Any claim about
    /// the same thing without a direction makes the match too weak.
    fn moving(&self, mut claims: Vec<&'a Claim>) -> Vec<&'a Claim> {
        let named = periods(self.words);
        claims.retain(|claim| {
            claim.way.is_some()
                && (named.is_empty() || claim.period.is_none_or(|period| named.contains(&period)))
        });
        claims
    }

    fn signs(&self, found: &mut Vec<String>) {
        const LOSS: [&str; 14] = [
            "negative",
            "loss",
            "losses",
            "loses",
            "losing",
            "lost",
            "burn",
            "burned",
            "burning",
            "burns",
            "outflow",
            "minus",
            "unprofitable",
            "deficit",
        ];
        for (at, token) in self.words.iter().enumerate() {
            let Some(number) = token.number else { continue };
            let claims = self.with_value(at);
            if claims.is_empty() {
                continue;
            }
            let from = at.saturating_sub(3);
            let near = self.words[from..at]
                .iter()
                .any(|word| LOSS.contains(&word.low.as_str()));
            let anywhere = self
                .words
                .iter()
                .any(|word| LOSS.contains(&word.low.as_str()));
            let fits = claims
                .iter()
                .any(|claim| match (claim.negative, claim.way) {
                    (Some(true), _) => number.minus || anywhere,
                    (Some(false), _) => !number.minus && !near,
                    (None, Some(Way::Up)) => !number.minus,
                    (None, Some(Way::Down)) => !number.plus,
                    (None, _) => true,
                });
            if !fits {
                found.push(format!("wrong sign for {}", token.raw));
            }
        }
    }

    fn sides(&self, found: &mut Vec<String>) {
        if supposed(self.words) {
            return;
        }
        for at in 0..self.words.len() {
            let Some((side, taken)) = side_of(self.words, at) else {
                continue;
            };
            // "Over the last 3 months the market rose" compares nothing.
            if self.words[at].low == "over"
                && !periods(&self.words[at + 1..self.words.len().min(at + 5)]).is_empty()
            {
                continue;
            }
            let not = negated(self.words, at);
            let mut judge = |expected: Vec<Side>| {
                if !expected.is_empty() && !expected.iter().any(|known| (*known == side) != not) {
                    found.push(format!("wrong side: {}", self.words[at].raw));
                }
            };
            let window: Vec<usize> = (at + taken..self.words.len())
                .take(12)
                .take_while(|next| side_of(self.words, *next).is_none())
                .collect();
            // "The average is above the price" turns the comparison around.
            let turned = |claim: &Claim| {
                let compare = claim.compare.as_ref()?;
                let names = |words: &[String], at: &usize| words.contains(&self.words[*at].low);
                let first = window
                    .iter()
                    .find(|at| names(&claim.words, at) || names(&compare.words, at))?;
                let is_turned = !names(&compare.words, first);
                Some(if is_turned {
                    compare.side.turned()
                } else {
                    compare.side
                })
            };
            // "22% above the price".
            // "Fell 5% over 3 months" compares nothing.
            let time = matches!(self.words[at].low.as_str(), "over" | "under");
            if !time
                && let Some(before) = at.checked_sub(1)
                && self.words[before].number.is_some()
            {
                let expected: Vec<Side> = self
                    .with_value(before)
                    .into_iter()
                    .filter_map(|claim| {
                        turned(claim).or(claim.compare.as_ref().map(|compare| compare.side))
                    })
                    .collect();
                if !expected.is_empty() {
                    judge(expected);
                    continue;
                }
            }
            for next in window {
                let token = &self.words[next];
                let expected = |claim: &&Claim| {
                    let compare = claim.compare.as_ref()?;
                    let by_number = token.number.is_some_and(|number| {
                        compare
                            .values
                            .iter()
                            .any(|value| (value - number.value).abs() < 1e-9)
                    });
                    if by_number || compare.words.contains(&token.low) {
                        return Some(compare.side);
                    }
                    // Needs the other half before it.
                    let other = self.words[..at]
                        .iter()
                        .any(|before| compare.words.contains(&before.low));
                    (other && claim.words.contains(&token.low)).then(|| compare.side.turned())
                };
                judge(self.basis.claims.iter().filter_map(expected).collect());
            }
        }
    }

    fn periods(&self, found: &mut Vec<String>) {
        let named = periods(self.words);
        if named.is_empty() {
            return;
        }
        for (at, token) in self.words.iter().enumerate() {
            let claims = self.with_value(at);
            let fits = claims
                .iter()
                .any(|claim| claim.period.is_none_or(|period| named.contains(&period)));
            if !claims.is_empty() && !fits {
                found.push(format!("wrong period for {}", token.raw));
            }
        }
    }

    /// Whether a word names what a claim's ticker stands for.
    fn names_ticker(&self, token: &Token, ticker: &str) -> bool {
        if token.raw.trim_end_matches("'s") == ticker {
            return true;
        }
        if ticker == "SPY" {
            return MARKET.contains(&token.low.as_str());
        }
        self.is_own(ticker)
            && (SHARES.contains(&token.low.as_str())
                || token.low == "company"
                || (token.raw.starts_with(char::is_uppercase)
                    && self
                        .basis
                        .subject
                        .to_lowercase()
                        .split(|letter: char| !letter.is_alphanumeric())
                        .any(|word| word == token.low)))
    }

    fn is_own(&self, ticker: &str) -> bool {
        self.basis
            .subject
            .split(|letter: char| letter.is_whitespace() || letter == '(')
            .any(|word| word == ticker)
    }

    /// Whether a word names a ticker or company other than `ticker`.
    fn names_another(&self, at: usize, ticker: &str) -> bool {
        const TERMS: [&str; 26] = [
            "RSI", "MACD", "EPS", "SEC", "US", "USA", "UK", "EU", "CEO", "CFO", "ETF", "EBITDA",
            "GDP", "AI", "CPI", "FCF", "PE", "ATR", "SMA", "USD", "IPO", "FDA", "TTM", "YOY",
            "BUT", "NOT",
        ];
        let token = &self.words[at];
        if self.names_ticker(token, ticker) {
            return false;
        }
        let raw = token.raw.trim_end_matches("'s");
        let other_claim = self.basis.claims.iter().any(|claim| {
            claim
                .ticker
                .as_deref()
                .is_some_and(|other| other != ticker && self.names_ticker(token, other))
        });
        // "MSFT", which is in the facts as a similar company.
        let symbol = (2..=5).contains(&raw.len())
            && raw.chars().all(|letter| letter.is_ascii_uppercase())
            && !TERMS.contains(&raw)
            && self
                .basis
                .known
                .split(|letter: char| !letter.is_alphanumeric())
                .any(|word| word == raw);
        // "Microsoft's revenue".
        let owner = token.possessive
            && raw.starts_with(char::is_uppercase)
            && !matches!(
                token.low.as_str(),
                "it" | "today" | "last" | "year" | "company" | "analysts" | "street" | "that"
            )
            && !self.named(at + 1).is_empty();
        other_claim || symbol || owner
    }

    /// A number or a change of one ticker told about another. Only when the
    /// right one is not named at all: word order can't settle it otherwise.
    fn tickers(&self, found: &mut Vec<String>) {
        for at in 0..self.words.len() {
            let mut claims = self.with_value(at);
            if claims.is_empty()
                && self
                    .words
                    .get(at.wrapping_sub(1))
                    .is_some_and(|w| w.possessive)
            {
                claims = self.named(at);
            }
            if claims.is_empty() {
                continue;
            }
            let fits = claims.iter().any(|claim| {
                claim.ticker.as_deref().is_none_or(|ticker| {
                    let right = (0..self.words.len()).any(|word| {
                        // "Dell shares" are not this stock's.
                        let of_another = word > 0
                            && SHARES.contains(&self.words[word].low.as_str())
                            && self.names_another(word - 1, ticker);
                        self.names_ticker(&self.words[word], ticker) && !of_another
                    });
                    // In "a 5.2% drop, against 3.1% for SPY" SPY goes with 3.1%.
                    let between = |word: usize| {
                        (at.min(word) + 1..at.max(word)).any(|at| !self.with_value(at).is_empty())
                    };
                    right
                        || !(0..self.words.len())
                            .any(|word| self.names_another(word, ticker) && !between(word))
                })
            });
            if !fits {
                found.push(format!("wrong ticker for {}", self.words[at].raw));
            }
        }
    }

    fn conclusions(&self, found: &mut Vec<String>) {
        if supposed(self.words) {
            return;
        }
        for claim in &self.basis.claims {
            for phrase in &claim.never {
                let phrase: Vec<&str> = phrase.split(' ').collect();
                let at = (0..self.words.len()).find(|at| {
                    phrase.iter().enumerate().all(|(step, word)| {
                        self.words
                            .get(at + step)
                            .is_some_and(|token| token.low == *word)
                    })
                });
                let Some(at) = at else { continue };
                // "Nearly overbought" is not overbought.
                let nearly = self.words[at.saturating_sub(2)..at].iter().any(|word| {
                    matches!(
                        word.low.as_str(),
                        "near" | "nearly" | "almost" | "approaching" | "close" | "less"
                    )
                });
                if !nearly && !negated(self.words, at) {
                    found.push(format!("wrong conclusion: {}", phrase.join(" ")));
                }
            }
        }
    }
}
