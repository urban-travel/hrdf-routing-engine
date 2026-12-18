use hrdf_parser::{CoordinateSystem, Coordinates};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

use super::osm::FootWay;
use crate::isochrone::utils::distance_between_2_points;

/// Maximum length of an edge. Longer stretches are split with intermediate nodes.
pub const MAX_EDGE_LENGTH_M: f64 = 50.0;

/// Connected components smaller than this are dropped, so that nothing snaps onto islands such
/// as an isolated courtyard footway.
pub const MIN_COMPONENT_NODES: usize = 200;

/// Undirected walking graph in compressed sparse row form, built from OSM foot ways.
///
/// Ways are split at junctions and densified so that no edge is longer than
/// [`MAX_EDGE_LENGTH_M`]. This keeps the graph small (shape nodes in between are merged into the
/// edge length) while still providing evenly spaced, timed points for the isochrone area fill.
///
/// Edge costs are walking-equivalent lengths in decimeters: the edge length divided by the way's
/// speed factor. The walking speed itself is applied at query time.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct WalkGraph {
    /// Edges of node `i` are `offsets[i]..offsets[i + 1]`.
    offsets: Vec<u32>,
    targets: Vec<u32>,
    costs_dm: Vec<u32>,
    /// LV95 coordinates of each node.
    coordinates: Vec<Coordinates>,
}

impl WalkGraph {
    pub fn build(
        ways: &[FootWay],
        node_coordinates: &FxHashMap<i64, Coordinates>,
        min_component_nodes: usize,
    ) -> Self {
        let mut builder = Builder::new(ways, node_coordinates);
        for way in ways {
            builder.add_way(way);
        }
        let graph = Self::from_edges(builder.coordinates, &builder.edges);
        graph.without_small_components(min_component_nodes)
    }

    pub fn num_nodes(&self) -> usize {
        self.coordinates.len()
    }

    pub fn num_edges(&self) -> usize {
        self.targets.len() / 2
    }

    pub fn coordinates(&self, node: u32) -> Coordinates {
        self.coordinates[node as usize]
    }

    pub fn all_coordinates(&self) -> &[Coordinates] {
        &self.coordinates
    }

    /// Neighbors of `node` with the cost (decimeters) to reach them.
    pub fn neighbors(&self, node: u32) -> impl Iterator<Item = (u32, u32)> + '_ {
        let range = self.offsets[node as usize] as usize..self.offsets[node as usize + 1] as usize;
        self.targets[range.clone()]
            .iter()
            .copied()
            .zip(self.costs_dm[range].iter().copied())
    }

    /// Builds the CSR arrays, adding every edge in both directions.
    fn from_edges(coordinates: Vec<Coordinates>, edges: &[(u32, u32, u32)]) -> Self {
        let num_nodes = coordinates.len();
        let mut degree = vec![0u32; num_nodes + 1];
        for &(a, b, _) in edges {
            degree[a as usize + 1] += 1;
            degree[b as usize + 1] += 1;
        }
        let mut offsets = degree;
        for i in 1..offsets.len() {
            offsets[i] += offsets[i - 1];
        }
        let mut next = offsets.clone();
        let mut targets = vec![0u32; edges.len() * 2];
        let mut costs_dm = vec![0u32; edges.len() * 2];
        for &(a, b, cost) in edges {
            for (from, to) in [(a, b), (b, a)] {
                let slot = next[from as usize] as usize;
                targets[slot] = to;
                costs_dm[slot] = cost;
                next[from as usize] += 1;
            }
        }
        Self {
            offsets,
            targets,
            costs_dm,
            coordinates,
        }
    }

    /// Removes the connected components with fewer than `min_nodes` nodes.
    fn without_small_components(self, min_nodes: usize) -> Self {
        let num_nodes = self.num_nodes();
        let mut component = vec![u32::MAX; num_nodes];
        let mut sizes = Vec::new();
        let mut stack = Vec::new();
        for start in 0..num_nodes as u32 {
            if component[start as usize] != u32::MAX {
                continue;
            }
            let id = sizes.len() as u32;
            let mut size = 0;
            component[start as usize] = id;
            stack.push(start);
            while let Some(node) = stack.pop() {
                size += 1;
                for (next, _) in self.neighbors(node) {
                    if component[next as usize] == u32::MAX {
                        component[next as usize] = id;
                        stack.push(next);
                    }
                }
            }
            sizes.push(size);
        }

        let mut new_index = vec![u32::MAX; num_nodes];
        let mut coordinates = Vec::new();
        for node in 0..num_nodes {
            if sizes[component[node] as usize] >= min_nodes {
                new_index[node] = coordinates.len() as u32;
                coordinates.push(self.coordinates[node]);
            }
        }
        if coordinates.len() == num_nodes {
            return self;
        }

        let mut edges = Vec::new();
        for node in 0..num_nodes as u32 {
            for (next, cost) in self.neighbors(node) {
                // Each undirected edge is stored twice; keep one copy.
                if node < next && new_index[node as usize] != u32::MAX {
                    edges.push((new_index[node as usize], new_index[next as usize], cost));
                }
            }
        }
        Self::from_edges(coordinates, &edges)
    }
}

/// Splits ways at junctions and densifies them into edges of at most [`MAX_EDGE_LENGTH_M`].
struct Builder<'a> {
    node_coordinates: &'a FxHashMap<i64, Coordinates>,
    /// Number of times each OSM node is referenced by a way. More than one means junction.
    ref_count: FxHashMap<i64, u32>,
    node_by_osm_id: FxHashMap<i64, u32>,
    coordinates: Vec<Coordinates>,
    edges: Vec<(u32, u32, u32)>,
}

impl<'a> Builder<'a> {
    fn new(ways: &[FootWay], node_coordinates: &'a FxHashMap<i64, Coordinates>) -> Self {
        let mut ref_count = FxHashMap::default();
        for id in ways.iter().flat_map(|w| w.nodes.iter()) {
            *ref_count.entry(*id).or_insert(0) += 1;
        }
        Self {
            node_coordinates,
            ref_count,
            node_by_osm_id: FxHashMap::default(),
            coordinates: Vec::new(),
            edges: Vec::new(),
        }
    }

    fn osm_node(&mut self, id: i64) -> u32 {
        if let Some(&node) = self.node_by_osm_id.get(&id) {
            return node;
        }
        let node = self.new_node(self.node_coordinates[&id]);
        self.node_by_osm_id.insert(id, node);
        node
    }

    fn new_node(&mut self, coordinates: Coordinates) -> u32 {
        self.coordinates.push(coordinates);
        (self.coordinates.len() - 1) as u32
    }

    fn add_edge(&mut self, from: u32, to: u32, length_m: f64, speed_factor: f64) {
        if from != to {
            let cost_dm = (length_m * 10.0 / speed_factor).round() as u32;
            self.edges.push((from, to, cost_dm));
        }
    }

    fn add_way(&mut self, way: &FootWay) {
        // Nodes missing from the extract (e.g. beyond the border) split the way.
        for run in way
            .nodes
            .split(|id| !self.node_coordinates.contains_key(id))
            .filter(|run| run.len() >= 2)
        {
            self.add_run(run, way.speed_factor);
        }
    }

    fn add_run(&mut self, run: &[i64], speed_factor: f64) {
        let mut last = self.osm_node(run[0]);
        // Length walked since `last`.
        let mut length = 0.0;

        for (i, pair) in run.windows(2).enumerate() {
            let (p, q) = (pair[0], pair[1]);
            let (cp, cq) = (self.node_coordinates[&p], self.node_coordinates[&q]);
            let segment = distance_between_2_points(cp, cq);

            // Keep the shape node p if going on to q would make the edge too long.
            if length > 0.0 && length + segment > MAX_EDGE_LENGTH_M {
                let node = self.osm_node(p);
                self.add_edge(last, node, length, speed_factor);
                last = node;
                length = 0.0;
            }

            // Split a single long segment into equal pieces.
            if segment > MAX_EDGE_LENGTH_M {
                let pieces = (segment / MAX_EDGE_LENGTH_M).ceil() as usize;
                let piece = segment / pieces as f64;
                for k in 1..pieces {
                    let t = k as f64 / pieces as f64;
                    let node = self.new_node(interpolate(cp, cq, t));
                    self.add_edge(last, node, piece, speed_factor);
                    last = node;
                }
                length = piece;
            } else {
                length += segment;
            }

            let is_last = i + 2 == run.len();
            if is_last || self.ref_count[&q] > 1 {
                let node = self.osm_node(q);
                self.add_edge(last, node, length, speed_factor);
                last = node;
                length = 0.0;
            }
        }
    }
}

fn interpolate(a: Coordinates, b: Coordinates, t: f64) -> Coordinates {
    let (ae, an) = (a.easting().unwrap(), a.northing().unwrap());
    let (be, bn) = (b.easting().unwrap(), b.northing().unwrap());
    Coordinates::new(
        CoordinateSystem::LV95,
        ae + (be - ae) * t,
        an + (bn - an) * t,
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn lv95(e: f64, n: f64) -> Coordinates {
        Coordinates::new(CoordinateSystem::LV95, 2_600_000.0 + e, 1_200_000.0 + n)
    }

    fn way(nodes: &[i64]) -> FootWay {
        FootWay {
            nodes: nodes.to_vec(),
            speed_factor: 1.0,
        }
    }

    fn total_cost(graph: &WalkGraph) -> u64 {
        (0..graph.num_nodes() as u32)
            .flat_map(|n| graph.neighbors(n))
            .map(|(_, c)| c as u64)
            .sum::<u64>()
            / 2
    }

    #[test]
    fn crossing_ways_share_their_junction() {
        // A horizontal and a vertical way of 40 m crossing at node 3.
        let coordinates = FxHashMap::from_iter([
            (1, lv95(-20.0, 0.0)),
            (3, lv95(0.0, 0.0)),
            (2, lv95(20.0, 0.0)),
            (4, lv95(0.0, -20.0)),
            (5, lv95(0.0, 20.0)),
        ]);
        let graph = WalkGraph::build(&[way(&[1, 3, 2]), way(&[4, 3, 5])], &coordinates, 1);
        assert_eq!(graph.num_nodes(), 5);
        assert_eq!(graph.num_edges(), 4);
        let junction = (0..5)
            .find(|&n| graph.neighbors(n).count() == 4)
            .expect("junction with 4 neighbors");
        assert_eq!(
            graph.coordinates(junction).easting(),
            lv95(0.0, 0.0).easting()
        );
        assert!(graph.neighbors(junction).all(|(_, c)| c == 200));
    }

    #[test]
    fn shape_nodes_are_merged_into_edges_of_at_most_max_length() {
        // A straight 100 m way with a shape node every 10 m.
        let coordinates = FxHashMap::from_iter((0..=10).map(|i| (i, lv95(10.0 * i as f64, 0.0))));
        let ids: Vec<_> = (0..=10).collect();
        let graph = WalkGraph::build(&[way(&ids)], &coordinates, 1);
        assert_eq!(graph.num_nodes(), 3, "nodes at 0 m, 50 m and 100 m");
        assert_eq!(
            total_cost(&graph),
            1000,
            "total length is kept (decimeters)"
        );
        assert!(
            (0..3)
                .flat_map(|n| graph.neighbors(n))
                .all(|(_, c)| c as f64 <= MAX_EDGE_LENGTH_M * 10.0)
        );
    }

    #[test]
    fn long_segments_are_split_into_equal_pieces() {
        // One 120 m segment becomes 3 edges of 40 m.
        let coordinates = FxHashMap::from_iter([(1, lv95(0.0, 0.0)), (2, lv95(120.0, 0.0))]);
        let graph = WalkGraph::build(&[way(&[1, 2])], &coordinates, 1);
        assert_eq!(graph.num_nodes(), 4);
        assert_eq!(graph.num_edges(), 3);
        assert!(
            (0..4)
                .flat_map(|n| graph.neighbors(n))
                .all(|(_, c)| c == 400)
        );
    }

    #[test]
    fn steps_are_more_expensive() {
        let coordinates = FxHashMap::from_iter([(1, lv95(0.0, 0.0)), (2, lv95(10.0, 0.0))]);
        let steps = FootWay {
            nodes: vec![1, 2],
            speed_factor: 0.5,
        };
        let graph = WalkGraph::build(&[steps], &coordinates, 1);
        assert_eq!(total_cost(&graph), 200);
    }

    #[test]
    fn nodes_missing_from_the_extract_split_the_way() {
        let coordinates = FxHashMap::from_iter([
            (1, lv95(0.0, 0.0)),
            (2, lv95(10.0, 0.0)),
            (4, lv95(30.0, 0.0)),
            (5, lv95(40.0, 0.0)),
        ]);
        let graph = WalkGraph::build(&[way(&[1, 2, 3, 4, 5])], &coordinates, 1);
        assert_eq!(graph.num_edges(), 2, "1-2 and 4-5, nothing across the gap");
    }

    #[test]
    fn small_components_are_dropped() {
        // A long way (13 nodes) and a separate short one (2 nodes).
        let mut coordinates =
            FxHashMap::from_iter((0..=6).map(|i| (i, lv95(100.0 * i as f64, 0.0))));
        coordinates.insert(100, lv95(0.0, 500.0));
        coordinates.insert(101, lv95(10.0, 500.0));
        let ids: Vec<_> = (0..=6).collect();
        let graph = WalkGraph::build(&[way(&ids), way(&[100, 101])], &coordinates, 3);
        assert_eq!(graph.num_nodes(), 13);
        assert!(
            graph
                .all_coordinates()
                .iter()
                .all(|c| c.northing() == lv95(0.0, 0.0).northing())
        );
        // Every remaining edge points at a valid node.
        assert!(
            (0..graph.num_nodes() as u32)
                .flat_map(|n| graph.neighbors(n))
                .all(|(t, _)| (t as usize) < graph.num_nodes())
        );
    }
}
