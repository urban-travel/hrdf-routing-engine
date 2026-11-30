use chrono::Duration;
use hrdf_parser::{Coordinates, DataStorage, Stop};

#[cfg(feature = "walk-network")]
use crate::isochrone::contour_line::{GridPoints, create_mixed_grid};
use crate::isochrone::{
    IsochroneDisplayMode,
    constants::WALKING_SPEED_IN_KILOMETERS_PER_HOUR,
    contour_line::create_grid,
    get_bounding_box,
    utils::{straight_line_walk_duration, time_to_distance},
};

#[cfg(feature = "walk-network")]
pub use network::{DEFAULT_MAX_OFFROAD_DISTANCE_M, DEFAULT_MAX_START_WALK_MINUTES, NetworkWalk};

/// How walking before the first vehicle and after the last one is modeled. Walking between two
/// vehicles is never modeled here: it only comes from the HRDF footpaths used by the routing
/// algorithm.
#[derive(Debug, Clone, Default)]
pub enum WalkModel {
    /// Walk in a straight line at constant speed.
    #[default]
    StraightLine,
    /// Walk along the OpenStreetMap pedestrian network.
    #[cfg(feature = "walk-network")]
    Network(NetworkWalk),
}

impl WalkModel {
    /// Whether walking follows the OpenStreetMap network.
    pub fn is_network(&self) -> bool {
        match self {
            WalkModel::StraightLine => false,
            #[cfg(feature = "walk-network")]
            WalkModel::Network(_) => true,
        }
    }

    /// Stops from which the public transport search starts (or, in reverse, at which it ends),
    /// with their walk duration.
    ///
    /// In a straight line, these are the `num_starting_points` closest stops. Along the network,
    /// real walk times put many stops at similar distances, so every stop within a short walk is
    /// used, and at least the `num_starting_points` closest ones.
    pub(crate) fn starting_stops<'a>(
        &self,
        data_storage: &'a DataStorage,
        latitude: f64,
        longitude: f64,
        time_limit: Duration,
        num_starting_points: usize,
    ) -> Vec<(&'a Stop, Duration)> {
        let stops = self.access_stops(data_storage, latitude, longitude, time_limit);
        match self {
            WalkModel::StraightLine => stops.into_iter().take(num_starting_points).collect(),
            #[cfg(feature = "walk-network")]
            WalkModel::Network(network) => stops
                .into_iter()
                .enumerate()
                .filter(|(i, (_, walk))| {
                    *i < num_starting_points || *walk <= network.max_start_walk()
                })
                .map(|(_, stop)| stop)
                .collect(),
        }
    }

    /// Stops that can be walked to from (or from which one can walk to) the given point within
    /// `time_limit`, with their walk duration. Sorted by remaining time, the largest first.
    pub(crate) fn access_stops<'a>(
        &self,
        data_storage: &'a DataStorage,
        latitude: f64,
        longitude: f64,
        time_limit: Duration,
    ) -> Vec<(&'a Stop, Duration)> {
        // Straight-line walk to every stop. A walk along the network is never shorter than the
        // straight line, so stops that cannot be reached in a straight line are left out early.
        let straight_line = data_storage
            .stops()
            .entries()
            .into_iter()
            .filter(|stop| stop.wgs84_coordinates().is_some())
            .map(|stop| (stop, straight_line_walk_duration(latitude, longitude, stop)));

        let walks: Vec<(&Stop, Duration)> = match self {
            WalkModel::StraightLine => straight_line.collect(),
            #[cfg(feature = "walk-network")]
            WalkModel::Network(network) => {
                // Haversine (used above) and LV95 distances differ by less than 0.1%, far less
                // than the one minute of slack required below, so this filter loses no stop.
                let candidates: Vec<_> = straight_line
                    .filter(|(_, walk)| *walk < time_limit)
                    .collect();
                network.access_walks(latitude, longitude, candidates, time_limit)
            }
        };

        let mut stops = walks
            .into_iter()
            .filter_map(|(stop, walk)| {
                let remaining_minutes = (time_limit - walk).num_minutes();
                (remaining_minutes > 0).then_some((stop, walk, remaining_minutes))
            })
            .collect::<Vec<_>>();
        // Sort by remaining time descending (most slack first).
        stops.sort_by(|(_, _, lhs), (_, _, rhs)| rhs.cmp(lhs));
        stops
            .into_iter()
            .map(|(stop, walk, _)| (stop, walk))
            .collect()
    }

    /// Points (LV95) with the time at which they are reached, from which the isochrone area is
    /// built. `reached` holds the reached stops (and the origin point) with their durations.
    pub(crate) fn area_points(
        &self,
        reached: Vec<(Coordinates, Duration)>,
        time_limit: Duration,
    ) -> AreaPoints {
        let search_radius = self.grid_search_radius(time_limit);
        match self {
            WalkModel::StraightLine => AreaPoints {
                points: reached,
                search_radius,
                #[cfg(feature = "walk-network")]
                beyond_network: None,
            },
            #[cfg(feature = "walk-network")]
            WalkModel::Network(network) => AreaPoints {
                points: network.area_points(reached.clone(), time_limit),
                search_radius,
                beyond_network: Some(BeyondNetwork {
                    reached,
                    network: network.network(),
                }),
            },
        }
    }

    /// Whether an HRDF footpath may be the first or the last leg of a public transport journey.
    /// Footpaths between two vehicles are always used.
    pub(crate) fn uses_end_footpaths(&self) -> bool {
        match self {
            WalkModel::StraightLine => true,
            // The walk at the ends comes from the network.
            #[cfg(feature = "walk-network")]
            WalkModel::Network(_) => false,
        }
    }

    /// Radius around each area point in which the contour grid looks for points to walk from.
    pub(crate) fn grid_search_radius(&self, time_limit: Duration) -> f64 {
        match self {
            WalkModel::StraightLine => {
                time_to_distance(time_limit, WALKING_SPEED_IN_KILOMETERS_PER_HOUR)
            }
            #[cfg(feature = "walk-network")]
            WalkModel::Network(network) => network.max_offroad_distance_m(),
        }
    }

    /// How the isochrone polygons are drawn. Area points along the network are far too many to
    /// draw a circle around each, so the network always uses the contour grid.
    pub(crate) fn display_mode(&self, requested: IsochroneDisplayMode) -> IsochroneDisplayMode {
        match self {
            WalkModel::StraightLine => requested,
            #[cfg(feature = "walk-network")]
            WalkModel::Network(_) => {
                if requested != IsochroneDisplayMode::ContourLine {
                    log::debug!(
                        "Walking along the network: using contour lines instead of circles"
                    );
                }
                IsochroneDisplayMode::ContourLine
            }
        }
    }

    /// Bounding box (LV95) of the contour grid. Along the network, the grid points are placed on
    /// the centers of the 100 m hectare grid, so that surfaces of different queries line up.
    pub(crate) fn align_bounding_box(
        &self,
        bounding_box: ((f64, f64), (f64, f64)),
    ) -> ((f64, f64), (f64, f64)) {
        match self {
            WalkModel::StraightLine => bounding_box,
            #[cfg(feature = "walk-network")]
            WalkModel::Network(_) => network::align_to_hectare_centers(bounding_box),
        }
    }
}

/// The points the isochrone area is built from, with the time at which they are reached.
#[derive(Debug)]
pub(crate) struct AreaPoints {
    /// The area is walked from these points in a straight line, up to `search_radius`.
    points: Vec<(Coordinates, Duration)>,
    search_radius: f64,
    /// Along the network: where the network has no data, the area is walked in a straight line
    /// from the reached points instead.
    #[cfg(feature = "walk-network")]
    beyond_network: Option<BeyondNetwork>,
}

#[cfg(feature = "walk-network")]
#[derive(Debug)]
struct BeyondNetwork {
    reached: Vec<(Coordinates, Duration)>,
    network: std::sync::Arc<crate::WalkNetwork>,
}

impl AreaPoints {
    /// The points walked from (for circles, only drawn in a straight line).
    pub(crate) fn points(&self) -> &[(Coordinates, Duration)] {
        &self.points
    }

    /// The (LV95) bounding box of the area that can be reached within `time_limit`.
    pub(crate) fn bounding_box(&self, time_limit: Duration) -> ((f64, f64), (f64, f64)) {
        let bounding_box = get_bounding_box(&self.points, time_limit);
        #[cfg(feature = "walk-network")]
        if let Some(beyond) = &self.beyond_network {
            let ((x0, y0), (x1, y1)) = bounding_box;
            let ((u0, v0), (u1, v1)) = get_bounding_box(&beyond.reached, time_limit);
            return ((x0.min(u0), y0.min(v0)), (x1.max(u1), y1.max(v1)));
        }
        bounding_box
    }

    /// The contour grid: the time at which each cell is reached.
    pub(crate) fn grid(
        &self,
        bounding_box: ((f64, f64), (f64, f64)),
        time_limit: Duration,
        dx: f64,
        num_threads: usize,
    ) -> (Vec<(Coordinates, Duration)>, usize, usize, f64) {
        #[cfg(feature = "walk-network")]
        if let Some(beyond) = &self.beyond_network {
            let sources = [
                GridPoints {
                    points: &self.points,
                    search_radius: self.search_radius,
                },
                GridPoints {
                    points: &beyond.reached,
                    search_radius: time_to_distance(
                        time_limit,
                        WALKING_SPEED_IN_KILOMETERS_PER_HOUR,
                    ),
                },
            ];
            let coverage = beyond.network.coverage();
            return create_mixed_grid(
                &sources,
                |cell| usize::from(!coverage.contains(cell)),
                bounding_box,
                time_limit,
                dx,
                num_threads,
            );
        }
        create_grid(
            &self.points,
            bounding_box,
            time_limit,
            self.search_radius,
            dx,
            num_threads,
        )
    }
}

#[cfg(feature = "walk-network")]
mod network {
    use std::sync::Arc;

    use chrono::Duration;
    use hrdf_parser::{CoordinateSystem, Coordinates, Stop};

    use crate::{
        isochrone::{
            constants::WALKING_SPEED_IN_KILOMETERS_PER_HOUR,
            utils::{distance_to_time, time_to_distance, wgs84_to_lv95},
        },
        walk_network::WalkNetwork,
    };

    /// Default distance in meters a cell of the contour grid may be from the walking network.
    pub const DEFAULT_MAX_OFFROAD_DISTANCE_M: f64 = 100.0;

    /// Default walk in minutes within which every stop is used as a starting point.
    pub const DEFAULT_MAX_START_WALK_MINUTES: i64 = 5;

    /// Points farther than this (in meters) from the walking network are not snapped to it.
    const MAX_SNAP_DISTANCE_M: f64 = 300.0;

    /// Side of the hectare grid in meters.
    const HECTARE_SIDE_M: f64 = 100.0;

    /// Walking along the OpenStreetMap pedestrian network.
    #[derive(Debug, Clone)]
    pub struct NetworkWalk {
        network: Arc<WalkNetwork>,
        max_offroad_distance_m: f64,
        max_start_walk: Duration,
    }

    /// Walking cost on the network (decimeters at normal walking speed) of a duration.
    fn duration_to_cost(duration: Duration) -> u32 {
        let duration = duration.max(Duration::zero());
        (time_to_distance(duration, WALKING_SPEED_IN_KILOMETERS_PER_HOUR) * 10.0).round() as u32
    }

    fn meters_to_cost(meters: f64) -> u32 {
        (meters * 10.0).round() as u32
    }

    fn cost_to_duration(cost: u32) -> Duration {
        distance_to_time(cost as f64 / 10.0, WALKING_SPEED_IN_KILOMETERS_PER_HOUR)
    }

    impl NetworkWalk {
        /// `max_offroad_distance_m`: how far an isochrone reaches beyond the network.
        /// `max_start_walk`: every stop within this walk is a starting point.
        pub fn new(
            network: Arc<WalkNetwork>,
            max_offroad_distance_m: f64,
            max_start_walk: Duration,
        ) -> Self {
            Self {
                network,
                max_offroad_distance_m,
                max_start_walk,
            }
        }

        pub fn max_offroad_distance_m(&self) -> f64 {
            self.max_offroad_distance_m
        }

        pub fn max_start_walk(&self) -> Duration {
            self.max_start_walk
        }

        pub(crate) fn network(&self) -> Arc<WalkNetwork> {
            Arc::clone(&self.network)
        }

        fn snap(&self, coordinates: Coordinates) -> Option<(u32, f64)> {
            self.network.nearest_node(coordinates, MAX_SNAP_DISTANCE_M)
        }

        /// Replaces the straight-line walks to the candidate stops by walks along the network.
        /// Stops that cannot be reached on foot within the limit are left out. Stops that are not
        /// on the network keep their straight-line walk, and so do all stops if the point itself
        /// is not on the network.
        pub(super) fn access_walks<'a>(
            &self,
            latitude: f64,
            longitude: f64,
            candidates: Vec<(&'a Stop, Duration)>,
            time_limit: Duration,
        ) -> Vec<(&'a Stop, Duration)> {
            let (easting, northing) = wgs84_to_lv95(latitude, longitude);
            let point = Coordinates::new(CoordinateSystem::LV95, easting, northing);
            let Some((node, snap_m)) = self.snap(point) else {
                log::warn!(
                    "({latitude}, {longitude}) is more than {MAX_SNAP_DISTANCE_M} m from the walking network, walking in a straight line"
                );
                return candidates;
            };

            let costs = self.network.graph().bounded_multi_source(
                &[(node, meters_to_cost(snap_m))],
                duration_to_cost(time_limit),
            );

            candidates
                .into_iter()
                .filter_map(|(stop, straight_line)| {
                    let Some((stop_node, stop_snap_m)) =
                        stop.lv95_coordinates().and_then(|c| self.snap(c))
                    else {
                        return Some((stop, straight_line));
                    };
                    costs
                        .get(&stop_node)
                        .map(|&cost| (stop, cost_to_duration(cost + meters_to_cost(stop_snap_m))))
                })
                .collect()
        }

        /// Walks along the network from every reached point, starting at the time it was
        /// reached, and returns every network node reached within the limit with its time.
        /// Points that are not on the network are kept as they are.
        pub(super) fn area_points(
            &self,
            reached: Vec<(Coordinates, Duration)>,
            time_limit: Duration,
        ) -> Vec<(Coordinates, Duration)> {
            let mut off_network = Vec::new();
            let seeds: Vec<_> = reached
                .into_iter()
                .filter_map(|(coordinates, duration)| match self.snap(coordinates) {
                    Some((node, snap_m)) => {
                        Some((node, duration_to_cost(duration) + meters_to_cost(snap_m)))
                    }
                    None => {
                        off_network.push((coordinates, duration));
                        None
                    }
                })
                .collect();

            let graph = self.network.graph();
            let costs = graph.bounded_multi_source(&seeds, duration_to_cost(time_limit));
            costs
                .into_iter()
                .map(|(node, cost)| (graph.coordinates(node), cost_to_duration(cost)))
                .chain(off_network)
                .collect()
        }
    }

    pub(super) fn align_to_hectare_centers(
        ((min_x, min_y), (max_x, max_y)): ((f64, f64), (f64, f64)),
    ) -> ((f64, f64), (f64, f64)) {
        let align = |v: f64| (v / HECTARE_SIDE_M).floor() * HECTARE_SIDE_M - HECTARE_SIDE_M / 2.0;
        ((align(min_x), align(min_y)), (max_x, max_y))
    }
}

#[cfg(all(test, feature = "walk-network"))]
mod tests {
    use std::sync::Arc;

    use chrono::Duration;
    use geo::{MultiPolygon, Polygon};
    use hrdf_parser::{CoordinateSystem, Coordinates};

    use super::*;
    use crate::walk_network::{CoverageArea, path_network};

    fn at(x: f64, y: f64) -> Coordinates {
        Coordinates::new(CoordinateSystem::LV95, 2_600_000.0 + x, 1_200_000.0 + y)
    }

    #[test]
    fn the_area_follows_the_network_where_it_has_data_and_straight_lines_beyond() {
        // A path going east from the stop, with data only in [-50, 2050] x [-1050, 1050], which
        // holds the four 1 km cells east of the stop entirely.
        let path: Vec<_> = (0..=20).map(|i| at(100.0 * i as f64, 0.0)).collect();
        let data: MultiPolygon = vec![Polygon::new(
            vec![
                (2_599_950.0, 1_198_950.0),
                (2_602_050.0, 1_198_950.0),
                (2_602_050.0, 1_201_050.0),
                (2_599_950.0, 1_201_050.0),
                (2_599_950.0, 1_198_950.0),
            ]
            .into(),
            vec![],
        )]
        .into();
        let network = path_network(&path).with_coverage(CoverageArea::from_polygon(&data));
        let walk = WalkModel::Network(NetworkWalk::new(
            Arc::new(network),
            DEFAULT_MAX_OFFROAD_DISTANCE_M,
            Duration::minutes(5),
        ));

        let time_limit = Duration::minutes(30);
        let area = walk.area_points(vec![(at(0.0, 0.0), Duration::zero())], time_limit);
        let bounding_box = area.bounding_box(time_limit);
        let (grid, _, _, _) = area.grid(bounding_box, time_limit, 100.0, 1);
        let time_at = |point: Coordinates| {
            grid.iter()
                .min_by(|(a, _), (b, _)| {
                    crate::isochrone::utils::distance_between_2_points(*a, point).total_cmp(
                        &crate::isochrone::utils::distance_between_2_points(*b, point),
                    )
                })
                .map(|(_, duration)| duration.num_seconds() as f64 / 60.0)
                .unwrap()
        };

        // Where the network has data: along the path, and nowhere 500 m away from it.
        assert!((time_at(at(1000.0, 0.0)) - 15.0).abs() < 0.5);
        assert_eq!(time_at(at(1000.0, 500.0)), 60.0);
        // Beyond it: in a straight line from the stop, 1 km west and 1.58 km north-west.
        assert!((time_at(at(-1000.0, 0.0)) - 15.0).abs() < 0.5);
        assert!((time_at(at(-500.0, 1500.0)) - 1581.0 / 4000.0 * 60.0).abs() < 0.5);
    }
}
