use std::{cmp::Reverse, collections::BinaryHeap};

use chrono::{Duration, NaiveTime};
use hrdf_parser::DataStorage;
use rustc_hash::FxHashMap;

const SECONDS_PER_DAY: i64 = 24 * 60 * 60;

/// Directed edges between stops, with their shortest time in seconds.
type Adjacency = FxHashMap<i32, Vec<(i32, u32)>>;

/// Lower bounds of the public transport time between Switzerland and the other HRDF stops.
///
/// The timetable is reduced to a graph that does not depend on the time of day: an edge joins two
/// consecutive stops of a journey, with the shortest ride between them of any journey, and every
/// HRDF footpath is an edge too. Waiting, stops at stations and transfers cost nothing, so the
/// shortest path in this graph is never longer than a real trip.
pub struct RideGraph {
    forward: Adjacency,
    backward: Adjacency,
}

/// Seconds from `from` to `to`, `to` being on the next day if it is earlier.
fn seconds_between(from: NaiveTime, to: NaiveTime) -> u32 {
    let seconds = (to - from).num_seconds();
    (if seconds < 0 {
        seconds + SECONDS_PER_DAY
    } else {
        seconds
    }) as u32
}

impl RideGraph {
    pub fn new(data_storage: &DataStorage) -> Self {
        let mut shortest: FxHashMap<(i32, i32), u32> = FxHashMap::default();
        let mut add = |from: i32, to: i32, seconds: u32| {
            if from != to {
                shortest
                    .entry((from, to))
                    .and_modify(|s| *s = (*s).min(seconds))
                    .or_insert(seconds);
            }
        };

        for journey in data_storage.journeys().entries() {
            for pair in journey.route().windows(2) {
                let departure = pair[0].departure_time().or(*pair[0].arrival_time());
                let arrival = pair[1].arrival_time().or(*pair[1].departure_time());
                if let (Some(departure), Some(arrival)) = (departure, arrival) {
                    add(
                        pair[0].stop_id(),
                        pair[1].stop_id(),
                        seconds_between(departure, arrival),
                    );
                }
            }
        }
        for footpath in data_storage.stop_connections().entries() {
            add(
                footpath.stop_id_1(),
                footpath.stop_id_2(),
                footpath.duration() as u32 * 60,
            );
        }

        Self::from_edges(shortest)
    }

    fn from_edges(edges: impl IntoIterator<Item = ((i32, i32), u32)>) -> Self {
        let mut forward = Adjacency::default();
        let mut backward = Adjacency::default();
        for ((from, to), seconds) in edges {
            forward.entry(from).or_default().push((to, seconds));
            backward.entry(to).or_default().push((from, seconds));
        }
        Self { forward, backward }
    }

    /// For every stop that is connected to the `seeds`, the shortest time to travel from any seed
    /// to it, or from it to any seed, whichever is shorter (isochrones go both ways).
    pub fn shortest_times(&self, seeds: &[i32]) -> FxHashMap<i32, Duration> {
        let mut times = shortest_paths(&self.forward, seeds);
        for (stop, seconds) in shortest_paths(&self.backward, seeds) {
            times
                .entry(stop)
                .and_modify(|s| *s = (*s).min(seconds))
                .or_insert(seconds);
        }
        times
            .into_iter()
            .map(|(stop, seconds)| (stop, Duration::seconds(seconds as i64)))
            .collect()
    }
}

/// Multi-source Dijkstra: seconds from the closest seed to every connected stop.
fn shortest_paths(adjacency: &Adjacency, seeds: &[i32]) -> FxHashMap<i32, u32> {
    let mut seconds: FxHashMap<i32, u32> = seeds.iter().map(|&s| (s, 0)).collect();
    let mut heap: BinaryHeap<_> = seeds.iter().map(|&s| Reverse((0, s))).collect();

    while let Some(Reverse((time, stop))) = heap.pop() {
        if seconds[&stop] < time {
            continue;
        }
        for &(next, edge) in adjacency.get(&stop).into_iter().flatten() {
            let next_time = time + edge;
            if seconds.get(&next).is_none_or(|&t| next_time < t) {
                seconds.insert(next, next_time);
                heap.push(Reverse((next_time, next)));
            }
        }
    }
    seconds
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rides_after_midnight_last_until_the_next_day() {
        let at = |h, m| NaiveTime::from_hms_opt(h, m, 0).unwrap();
        assert_eq!(seconds_between(at(8, 0), at(8, 30)), 1800);
        assert_eq!(seconds_between(at(23, 50), at(0, 10)), 1200);
    }

    #[test]
    fn the_shortest_time_is_the_quicker_way_there_or_back() {
        // 1 is in Switzerland. 2 is 10 min away and 3 is 30 min away by the direct ride, but
        // 20 min away through 2. 4 can only be left towards 1, in 40 min. 5 is not connected.
        let graph = RideGraph::from_edges([
            ((1, 2), 600),
            ((2, 3), 600),
            ((1, 3), 1800),
            ((4, 1), 2400),
            ((5, 6), 60),
        ]);
        let times = graph.shortest_times(&[1]);
        assert_eq!(times[&1], Duration::zero());
        assert_eq!(times[&2], Duration::minutes(10));
        assert_eq!(times[&3], Duration::minutes(20));
        assert_eq!(times[&4], Duration::minutes(40));
        assert!(!times.contains_key(&5));
    }
}
