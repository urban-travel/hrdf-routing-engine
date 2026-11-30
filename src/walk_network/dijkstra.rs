use std::{cmp::Reverse, collections::BinaryHeap};

use rustc_hash::FxHashMap;

use super::graph::WalkGraph;

impl WalkGraph {
    /// Walking cost (decimeters) from the closest seed to every node that can be reached with a
    /// cost of at most `limit_dm`. Each seed is `(node, starting cost)`.
    ///
    /// Distances are kept in a map rather than a vector over all nodes, so memory scales with the
    /// area reached, which matters when many searches run in parallel.
    pub fn bounded_multi_source(&self, seeds: &[(u32, u32)], limit_dm: u32) -> FxHashMap<u32, u32> {
        let mut costs: FxHashMap<u32, u32> = FxHashMap::default();
        let mut heap = BinaryHeap::new();

        for &(node, cost) in seeds {
            if cost <= limit_dm && costs.get(&node).is_none_or(|&c| cost < c) {
                costs.insert(node, cost);
                heap.push(Reverse((cost, node)));
            }
        }

        while let Some(Reverse((cost, node))) = heap.pop() {
            if costs[&node] < cost {
                continue;
            }
            for (next, edge_cost) in self.neighbors(node) {
                let next_cost = cost + edge_cost;
                if next_cost <= limit_dm && costs.get(&next).is_none_or(|&c| next_cost < c) {
                    costs.insert(next, next_cost);
                    heap.push(Reverse((next_cost, next)));
                }
            }
        }

        costs
    }
}

#[cfg(test)]
mod tests {
    use rustc_hash::FxHashMap;

    use super::super::{graph::tests::lv95, osm::FootWay};
    use super::*;

    /// A 5 x 5 grid of nodes 10 m apart, with ids `10 * row + col`.
    fn grid() -> (WalkGraph, impl Fn(i64, i64) -> u32) {
        let id = |r: i64, c: i64| 10 * r + c;
        let coordinates =
            FxHashMap::from_iter((0..5).flat_map(|r| {
                (0..5).map(move |c| (id(r, c), lv95(10.0 * c as f64, 10.0 * r as f64)))
            }));
        let mut ways = Vec::new();
        for r in 0..5 {
            ways.push(FootWay {
                nodes: (0..5).map(|c| id(r, c)).collect(),
                speed_factor: 1.0,
            });
        }
        for c in 0..5 {
            ways.push(FootWay {
                nodes: (0..5).map(|r| id(r, c)).collect(),
                speed_factor: 1.0,
            });
        }
        let graph = WalkGraph::build(&ways, &coordinates, 1);
        let node_at = {
            let positions: Vec<_> = graph.all_coordinates().to_vec();
            move |r: i64, c: i64| {
                let target = lv95(10.0 * c as f64, 10.0 * r as f64);
                positions
                    .iter()
                    .position(|p| {
                        p.easting() == target.easting() && p.northing() == target.northing()
                    })
                    .unwrap() as u32
            }
        };
        (graph, node_at)
    }

    #[test]
    fn single_source_costs_are_manhattan_distances() {
        let (graph, node_at) = grid();
        let costs = graph.bounded_multi_source(&[(node_at(0, 0), 0)], u32::MAX);
        assert_eq!(costs.len(), 25);
        for r in 0..5 {
            for c in 0..5 {
                assert_eq!(costs[&node_at(r, c)], 100 * (r + c) as u32);
            }
        }
    }

    #[test]
    fn the_limit_bounds_the_search() {
        let (graph, node_at) = grid();
        let costs = graph.bounded_multi_source(&[(node_at(0, 0), 0)], 200);
        // Nodes with r + c <= 2.
        assert_eq!(costs.len(), 6);
        assert!(costs.values().all(|&c| c <= 200));
    }

    #[test]
    fn multiple_seeds_take_the_cheapest_and_respect_starting_costs() {
        let (graph, node_at) = grid();
        let costs = graph.bounded_multi_source(
            &[
                (node_at(0, 0), 0),
                (node_at(4, 4), 50),
                (node_at(2, 2), 10_000),
            ],
            u32::MAX,
        );
        assert_eq!(costs[&node_at(4, 4)], 50);
        assert_eq!(costs[&node_at(0, 0)], 0);
        // (2, 2) is 400 from (0, 0) and 450 from (4, 4); its own seed is far more expensive.
        assert_eq!(costs[&node_at(2, 2)], 400);
        assert_eq!(costs[&node_at(3, 4)], 150);
    }

    #[test]
    fn seeds_above_the_limit_are_ignored() {
        let (graph, node_at) = grid();
        let costs = graph.bounded_multi_source(&[(node_at(0, 0), 500)], 400);
        assert!(costs.is_empty());
    }
}
