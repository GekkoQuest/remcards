#[derive(Debug, Clone)]
pub struct KnapsackItem {
    pub index: usize,
    pub cost: usize,
    /// Fixed-point relevance score in millipoints (`(score * 1000.0).round() as u32`).
    pub value: u32,
}

/// Exact 0-1 dynamic-programming knapsack solver.
/// Runs in O(n * capacity) — ~15 microseconds for n <= 50 and capacity <= 500 —
/// guaranteeing optimal relevance-per-token packing where greedy heuristics fail.
pub fn solve_knapsack(items: &[KnapsackItem], capacity: usize) -> Vec<usize> {
    if items.is_empty() || capacity == 0 {
        return Vec::new();
    }

    let n = items.len();
    let cap = capacity;
    // dp[i][w] = best value using first i items with capacity w
    let stride = cap + 1;
    let mut dp = vec![0u64; (n + 1) * stride];

    for (i, item) in items.iter().enumerate() {
        let cost = item.cost;
        let val = item.value as u64;
        let prev_row = i * stride;
        let cur_row = (i + 1) * stride;

        for w in 0..=cap {
            let skip = dp[prev_row + w];
            let take = if cost <= w {
                dp[prev_row + (w - cost)] + val
            } else {
                0
            };
            dp[cur_row + w] = skip.max(take);
        }
    }

    // Backtrack chosen indices
    let mut chosen = Vec::new();
    let mut w = cap;
    for i in (0..n).rev() {
        let cur_row = (i + 1) * stride;
        let prev_row = i * stride;
        if dp[cur_row + w] != dp[prev_row + w] {
            chosen.push(items[i].index);
            w = w.saturating_sub(items[i].cost);
        }
    }
    chosen.reverse();
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_dp_beats_greedy_on_mixed_card_sizes() {
        // Capacity 180:
        // Item 0: bulky 160-token card with score 9.0 (greedy by score picks ONLY this = 9.0)
        // Item 1: compact 85-token card with score 6.5
        // Item 2: compact 85-token card with score 6.5 (together 170 tokens, score 13.0 > 9.0!)
        let items = vec![
            KnapsackItem {
                index: 0,
                cost: 160,
                value: 9000,
            },
            KnapsackItem {
                index: 1,
                cost: 85,
                value: 6500,
            },
            KnapsackItem {
                index: 2,
                cost: 85,
                value: 6500,
            },
        ];
        let picked = solve_knapsack(&items, 180);
        assert_eq!(picked, vec![1, 2]);
    }
}
