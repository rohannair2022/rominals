//! Does a price trend, wander or return to its mean? Pure arithmetic.

// Not on screen yet.
#![cfg_attr(not(test), allow(dead_code))]

/// Lo and MacKinlay: the variance of `ratio.1`-day changes against that of
/// one-day changes. 1 for a random walk, above 1 when moves carry on, under 1
/// when they turn back.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct VarianceRatio {
    pub(crate) ratio: f64,
    /// Standard normal for a random walk, even when volatility comes and goes.
    pub(crate) z: f64,
}

/// `changes` are logarithmic. `None` without at least four spans of days.
pub(crate) fn variance_ratio(changes: &[f64], span: usize) -> Option<VarianceRatio> {
    let count = changes.len();
    if span < 2 || count < 4 * span || changes.iter().any(|c| !c.is_finite()) {
        return None;
    }
    let (n, q) = (count as f64, span as f64);
    let average = changes.iter().sum::<f64>() / n;
    let gaps: Vec<f64> = changes.iter().map(|c| c - average).collect();
    let total: f64 = gaps.iter().map(|g| g * g).sum();
    if total <= n * (average.abs() * 1e-12).powi(2) {
        return None;
    }
    let long: f64 = gaps
        .windows(span)
        .map(|window| window.iter().sum::<f64>().powi(2))
        .sum();
    // Both without bias: the long changes overlap.
    let long = long / (q * (n - q + 1.0) * (1.0 - q / n));
    let ratio = long / (total / (n - 1.0));
    let spread: f64 = (1..span)
        .map(|lag| {
            let shared: f64 = gaps[lag..]
                .iter()
                .zip(&gaps)
                .map(|(a, b)| a * a * b * b)
                .sum();
            (2.0 * (q - lag as f64) / q).powi(2) * shared / (total * total)
        })
        .sum();
    (spread > 0.0).then(|| VarianceRatio {
        ratio,
        z: (ratio - 1.0) / spread.sqrt(),
    })
}

/// Dickey and Fuller's test, with a constant and `lags` past changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct UnitRoot {
    /// How much of the distance to the mean is made up each day, below zero.
    pub(crate) pull: f64,
    pub(crate) statistic: f64,
}

impl UnitRoot {
    /// Below this, a random walk is rejected at 5% in a long series.
    pub(crate) const FIVE_PERCENT: f64 = -2.86;

    /// Days until half of the distance to the mean is gone. `None` when it
    /// does not return, or swings past the mean every day.
    pub(crate) fn half_life(self) -> Option<f64> {
        (self.pull > -1.0 && self.pull < 0.0)
            .then(|| -std::f64::consts::LN_2 / (1.0 + self.pull).ln())
    }
}

/// `levels` are logarithms of prices, or a spread. For a half-life use no lags.
pub(crate) fn unit_root(levels: &[f64], lags: usize) -> Option<UnitRoot> {
    let changes: Vec<f64> = levels.windows(2).map(|pair| pair[1] - pair[0]).collect();
    let width = lags + 2;
    let days = changes.len().checked_sub(lags)?;
    if days <= 2 * width || levels.iter().any(|level| !level.is_finite()) {
        return None;
    }
    // Everything measured from its mean, which takes care of the constant.
    let centred = |list: Vec<f64>| -> Vec<f64> {
        let average = list.iter().sum::<f64>() / list.len() as f64;
        list.iter().map(|value| value - average).collect()
    };
    let wanted = centred(changes[lags..].to_vec());
    let mut columns = vec![centred(levels[lags..levels.len() - 1].to_vec())];
    for lag in 1..=lags {
        columns.push(centred(changes[lags - lag..changes.len() - lag].to_vec()));
    }
    let dot = |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f64>();
    let size = columns.len();
    // The normal equations next to a unit matrix, which becomes the inverse.
    let mut table: Vec<Vec<f64>> = (0..size)
        .map(|i| {
            let mut row: Vec<f64> = columns.iter().map(|c| dot(&columns[i], c)).collect();
            row.push(dot(&columns[i], &wanted));
            row.extend((0..size).map(|j| f64::from(u8::from(i == j))));
            row
        })
        .collect();
    for i in 0..size {
        let before = dot(&columns[i], &columns[i]);
        let pivot = table[i][i];
        // Nothing left of this column once the ones before it are taken out.
        if pivot.is_nan() || pivot <= before * 1e-12 {
            return None;
        }
        for cell in &mut table[i] {
            *cell /= pivot;
        }
        let top = table[i].clone();
        for (j, row) in table.iter_mut().enumerate() {
            if j != i {
                let times = row[i];
                for (cell, above) in row.iter_mut().zip(&top) {
                    *cell -= times * above;
                }
            }
        }
    }
    let misses: f64 = (0..days)
        .map(|day| {
            let guess: f64 = (0..size).map(|i| table[i][size] * columns[i][day]).sum();
            (wanted[day] - guess).powi(2)
        })
        .sum();
    let pull = table[0][size];
    let error = (misses / (days - width) as f64 * table[0][size + 1]).sqrt();
    (error > 0.0).then(|| UnitRoot {
        pull,
        statistic: pull / error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SplitMix64, so every run sees the same cases.
    struct Draws(u64);

    impl Draws {
        fn next(&mut self) -> f64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut value = self.0;
            value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            ((value ^ (value >> 31)) >> 11) as f64 / (1u64 << 53) as f64 - 0.5
        }

        /// Each value keeps `share` of the last one.
        fn chain(&mut self, count: usize, share: f64) -> Vec<f64> {
            let mut value = 0.0;
            (0..count)
                .map(|_| {
                    value = share * value + self.next();
                    value
                })
                .collect()
        }
    }

    #[track_caller]
    fn close(a: f64, b: f64) {
        assert!((a - b).abs() <= 1e-8 * a.abs().max(b.abs()), "{a} {b}");
    }

    #[test]
    fn variance_ratio_by_hand_and_from_prices() {
        // 1, 1, -1, -1 twice: the pairs add up to 2, 0, -2, 0, 2, 0, -2, so
        // 16 / (2 * 7 * 0.75) over 8 / 7 is 4/3. Seven products of 1 over 64.
        let list = [1.0, 1.0, -1.0, -1.0, 1.0, 1.0, -1.0, -1.0];
        let found = variance_ratio(&list, 2).unwrap();
        close(found.ratio, 4.0 / 3.0);
        close(found.z, (1.0 / 3.0) / (7.0_f64 / 64.0).sqrt());
        assert_eq!(variance_ratio(&list, 3), None);
        assert_eq!(variance_ratio(&[0.1; 50], 2), None);

        let mut draws = Draws(1);
        for round in 0..100_usize {
            let list = draws.chain(80 + round, 0.3);
            let q = 2 + round % 9;
            let n = list.len();
            let mut price = vec![0.0];
            for change in &list {
                price.push(price[price.len() - 1] + change);
            }
            // As printed by Lo and MacKinlay, on prices.
            let drift = price[n] / n as f64;
            let one = (1..=n).map(|k| (price[k] - price[k - 1] - drift).powi(2));
            let one = one.sum::<f64>() / (n - 1) as f64;
            let m = q as f64 * (n - q + 1) as f64 * (1.0 - q as f64 / n as f64);
            let many = (q..=n).map(|k| (price[k] - price[k - q] - q as f64 * drift).powi(2));
            let many = many.sum::<f64>() / m;
            let mut theta = 0.0;
            for j in 1..q {
                let square = |k: usize| (price[k] - price[k - 1] - drift).powi(2);
                let top: f64 = (j + 1..=n).map(|k| square(k) * square(k - j)).sum();
                let below = (1..=n).map(square).sum::<f64>().powi(2);
                let delta = n as f64 * top / below;
                theta += (2.0 * (q - j) as f64 / q as f64).powi(2) * delta;
            }
            let found = variance_ratio(&list, q).unwrap();
            close(found.ratio, many / one);
            close(
                found.z,
                (n as f64).sqrt() * (many / one - 1.0) / theta.sqrt(),
            );
            // Size and direction do not matter.
            let turned: Vec<f64> = list.iter().map(|x| -3.0 * x).collect();
            close(variance_ratio(&turned, q).unwrap().z, found.z);
        }
        let z = |share| variance_ratio(&Draws(2).chain(3000, share), 5).unwrap().z;
        assert!(z(0.3) > 3.0 && z(-0.3) < -3.0 && z(0.0).abs() < 3.0);
    }

    #[test]
    fn unit_root_by_hand_and_by_taking_columns_out() {
        // Levels 0 1 0 1 ... : each step undoes the last, so the pull is -2.
        // With 1, 0.5, 0.25, ... it is exactly -1/2: half gone in a day.
        let swing: Vec<f64> = (0..20).map(|i| f64::from(i % 2)).collect();
        let found = unit_root(&swing, 0);
        assert!(found.is_none_or(|found| (found.pull + 2.0).abs() < 1e-9));
        let half = UnitRoot {
            pull: -0.5,
            statistic: 0.0,
        };
        close(half.half_life().unwrap(), 1.0);
        for pull in [0.1, 0.0, -1.0, -2.0] {
            assert_eq!(UnitRoot { pull, ..half }.half_life(), None);
        }
        assert_eq!(unit_root(&[1.0; 50], 1), None);
        assert_eq!(unit_root(&[1.0, 2.0, 4.0], 0), None);

        let mut draws = Draws(3);
        for round in 0..100_usize {
            let levels = draws.chain(60 + round, 0.8);
            let lags = round % 5;
            let changes: Vec<f64> = levels.windows(2).map(|p| p[1] - p[0]).collect();
            let days = changes.len() - lags;
            // Take the constant and the past changes out of both sides one at
            // a time, then draw a line through what is left.
            let mut others: Vec<Vec<f64>> = vec![vec![1.0; days]];
            for lag in 1..=lags {
                others.push((0..days).map(|d| changes[lags + d - lag]).collect());
            }
            let dot = |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f64>();
            let mut basis: Vec<Vec<f64>> = Vec::new();
            let clean = |mut list: Vec<f64>, basis: &[Vec<f64>]| {
                for _ in 0..2 {
                    for other in basis {
                        let part = dot(&list, other) / dot(other, other);
                        for (x, o) in list.iter_mut().zip(other) {
                            *x -= part * o;
                        }
                    }
                }
                list
            };
            for other in others {
                let left = clean(other, &basis);
                basis.push(left);
            }
            let x = clean(levels[lags..levels.len() - 1].to_vec(), &basis);
            let y = clean(changes[lags..].to_vec(), &basis);
            let pull = dot(&x, &y) / dot(&x, &x);
            let rest: f64 = x.iter().zip(&y).map(|(x, y)| (y - pull * x).powi(2)).sum();
            let error = (rest / (days - lags - 2) as f64 / dot(&x, &x)).sqrt();
            let found = unit_root(&levels, lags).unwrap();
            close(found.pull, pull);
            close(found.statistic, pull / error);
            // Neither the unit nor the starting level matters.
            let moved: Vec<f64> = levels.iter().map(|l| 7.0 - 2.0 * l).collect();
            close(unit_root(&moved, lags).unwrap().statistic, found.statistic);
        }
        // Keeping 0.9 a day halves the distance in 6.6 days.
        let slow = unit_root(&Draws(4).chain(20_000, 0.9), 0).unwrap();
        assert!((slow.half_life().unwrap() - 6.58).abs() < 0.6);
        assert!(slow.statistic < UnitRoot::FIVE_PERCENT);
        // Of 300 random walks about 5% are wrongly rejected.
        let wrong = (0..300)
            .filter(|seed| {
                let walk = Draws(100 + seed).chain(400, 1.0);
                unit_root(&walk, 1).unwrap().statistic < UnitRoot::FIVE_PERCENT
            })
            .count();
        assert!((4..=30).contains(&wrong), "{wrong}");
    }
}
