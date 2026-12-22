/// A set of numbers, as intervals in order, apart from each other.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Ranges(Vec<(u64, u64)>);

impl Ranges {
    /// Adds an inclusive interval.
    pub fn add(&mut self, mut from: u64, mut to: u64) {
        if from > to {
            return;
        }
        self.0.retain(|&(start, end)| {
            let touches = start <= to.saturating_add(1) && from <= end.saturating_add(1);
            if touches {
                from = from.min(start);
                to = to.max(end);
            }
            !touches
        });
        let position = self.0.partition_point(|&(start, _)| start < from);
        self.0.insert(position, (from, to));
    }

    /// The parts of an interval that are not in the set.
    pub fn missing(&self, from: u64, to: u64) -> Vec<(u64, u64)> {
        let mut missing = Vec::new();
        let mut next = from;
        for &(start, end) in &self.0 {
            if end < next {
                continue;
            }
            if start > to {
                break;
            }
            if start > next {
                missing.push((next, start - 1));
            }
            next = end + 1;
        }
        if next <= to {
            missing.push((next, to));
        }
        missing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_and_finds_what_is_missing() {
        let mut ranges = Ranges::default();
        assert_eq!(ranges.missing(1, 5), [(1, 5)]);
        ranges.add(10, 20);
        ranges.add(30, 40);
        ranges.add(5, 4);
        assert_eq!(ranges.missing(1, 50), [(1, 9), (21, 29), (41, 50)]);
        assert_eq!(ranges.missing(12, 18), []);
        assert_eq!(ranges.missing(15, 35), [(21, 29)]);
        ranges.add(21, 25);
        ranges.add(1, 3);
        assert_eq!(ranges, Ranges(vec![(1, 3), (10, 25), (30, 40)]));
        ranges.add(4, 35);
        assert_eq!(ranges, Ranges(vec![(1, 40)]));
    }
}
