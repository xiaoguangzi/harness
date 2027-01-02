//! Short-lived line coordinates for compaction. These do not grant write access.
pub(super) const MAX_RANGES: usize = 16;

pub(super) fn after_write(
    before: &str,
    after: &str,
    prior: Vec<(usize, usize)>,
) -> Vec<(usize, usize)> {
    if before.is_empty() || before.len().max(after.len()) > super::HASHED_BYTES as usize {
        return Vec::new();
    }
    let diff = similar::TextDiff::configure()
        .timeout(std::time::Duration::from_millis(100))
        .diff_lines(before, after);
    let mut ranges = Vec::new();
    // Keep changed hunks first, then translate unchanged reads to their
    // new coordinates. A deletion leaves a point at the join.
    let total = after.lines().count();
    for op in diff
        .ops()
        .iter()
        .filter(|op| op.tag() != similar::DiffTag::Equal)
        .take(MAX_RANGES)
    {
        let r = op.new_range();
        ranges.push((
            (r.start + 1).saturating_sub(4).max(1),
            (r.end + 4).min(total),
        ));
    }
    for (start, end) in prior {
        for op in diff
            .ops()
            .iter()
            .filter(|op| op.tag() == similar::DiffTag::Equal)
        {
            if ranges.len() >= MAX_RANGES {
                break;
            }
            let old = op.old_range();
            let a = old.start.max(start - 1);
            let b = old.end.min(end);
            if a < b {
                let new = op.new_range().start;
                ranges.push((new + a - old.start + 1, new + b - old.start));
            }
        }
    }
    ranges
}
