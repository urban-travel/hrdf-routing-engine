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
use network::{BEYOND_NETWORK_DETOUR, fade_in_time};
#[cfg(feature = "walk-network")]
pub use network::{DEFAULT_MAX_OFFROAD_DISTANCE_M, NetworkWalk};

/// Default walk in minutes within which every stop is used as a starting point.
pub const DEFAULT_MAX_START_WALK_MINUTES: i64 = 5;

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
    /// with their walk duration: every stop within `max_start_walk`, and at least the
    /// `num_starting_points` closest ones.
    pub(crate) fn starting_stops<'a>(
        &self,
        data_storage: &'a DataStorage,
        latitude: f64,
        longitude: f64,
        time_limit: Duration,
        num_starting_points: usize,
        max_start_walk: Duration,
    ) -> Vec<(&'a Stop, Duration)> {
        self.access_stops(data_storage, latitude, longitude, time_limit)
            .into_iter()
            .enumerate()
            .filter(|(i, (_, walk))| *i < num_starting_points || *walk <= max_start_walk)
            .map(|(_, stop)| stop)
            .collect()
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
            WalkModel::Network(walk) => {
                let network = walk.network();
                let coverage = network.coverage();
                // Beyond the network, the walk goes on in a straight line from where it leaves the
                // network's area, never from deep inside it: from the points reached along the
                // network at its edge, and from the reached points outside it. Walks from the
                // points outside it that are not on the network also go on into it, as they
                // cannot go along it.
                let outside: Vec<_> = reached
                    .iter()
                    .copied()
                    .filter(|&(coordinates, _)| !coverage.contains(coordinates))
                    .collect();
                let off_network = outside
                    .iter()
                    .copied()
                    .filter(|&(coordinates, _)| !walk.is_on_network(coordinates))
                    .collect();
                let points = walk.area_points(reached, time_limit);
                let leaving = points
                    .iter()
                    .copied()
                    .filter(|&(coordinates, _)| coverage.is_at_edge(coordinates))
                    .chain(outside)
                    .collect();
                AreaPoints {
                    points,
                    search_radius,
                    beyond_network: Some(BeyondNetwork {
                        leaving,
                        off_network,
                        network,
                    }),
                }
            }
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
    /// from the points where walks leave the network's area. Walks from the points outside it
    /// that are not on the network also reach into it.
    #[cfg(feature = "walk-network")]
    beyond_network: Option<BeyondNetwork>,
}

#[cfg(feature = "walk-network")]
#[derive(Debug)]
struct BeyondNetwork {
    /// The points from which walks leave the network's area.
    leaving: Vec<(Coordinates, Duration)>,
    /// The reached points outside the network's area that are not on the network (included in
    /// `leaving`).
    off_network: Vec<(Coordinates, Duration)>,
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
            let ((u0, v0), (u1, v1)) = get_bounding_box(&beyond.leaving, time_limit);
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
            let beyond_radius = time_to_distance(time_limit, WALKING_SPEED_IN_KILOMETERS_PER_HOUR)
                / BEYOND_NETWORK_DETOUR;
            let sources = [
                GridPoints {
                    points: &self.points,
                    search_radius: self.search_radius,
                    detour: 1.0,
                },
                GridPoints {
                    points: &beyond.leaving,
                    search_radius: beyond_radius,
                    detour: BEYOND_NETWORK_DETOUR,
                },
                GridPoints {
                    points: &beyond.off_network,
                    search_radius: beyond_radius,
                    detour: BEYOND_NETWORK_DETOUR,
                },
            ];
            let coverage = beyond.network.coverage();
            let zero = Duration::zero();
            return create_mixed_grid(
                &sources,
                |cell| {
                    if !coverage.contains(cell) {
                        return vec![(1, zero)];
                    }
                    // Near the edge of the network's area, the walks leaving it fade into it.
                    match coverage.depth(cell).and_then(fade_in_time) {
                        Some(extra) => vec![(0, zero), (2, zero), (1, extra)],
                        None => vec![(0, zero), (2, zero)],
                    }
                },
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

    /// How fast the walks leaving the network's area fade into it (see [`fade_in_time`]).
    const FADE_IN_FACTOR: f64 = 1.0;

    /// Depth in meters of the band along the edge of the network's area into which the walks
    /// leaving it fade (the cell size of the area, the farthest [`CoverageArea::depth`] reaches).
    const FADE_IN_DEPTH_M: f64 = 1000.0;

    /// Extra time of a walk leaving the network's area to a point `depth` meters inside it. The
    /// area has the network's foot ways only, so such a walk does not exist; it smooths the
    /// change between the straight lines beyond the area and the network inside it, which would
    /// otherwise follow the area's cells. It starts at 0 at the edge and has no limit at
    /// [`FADE_IN_DEPTH_M`] (`None` from there on).
    ///
    /// [`CoverageArea::depth`]: crate::walk_network::CoverageArea::depth
    pub fn fade_in_time(depth: f64) -> Option<Duration> {
        let ratio = depth / FADE_IN_DEPTH_M;
        (ratio < 1.0).then(|| {
            distance_to_time(
                FADE_IN_FACTOR * depth / (1.0 - ratio),
                WALKING_SPEED_IN_KILOMETERS_PER_HOUR,
            )
        })
    }

    /// Where the network has no data, walks are this many times as long as the straight line:
    /// the median detour along the Swiss network for walks of 1 to 2.5 km (measured in 2026-12).
    pub const BEYOND_NETWORK_DETOUR: f64 = 1.35;

    /// Points farther than this (in meters) from the walking network are not snapped to it.
    const MAX_SNAP_DISTANCE_M: f64 = 300.0;

    /// Side of the hectare grid in meters.
    const HECTARE_SIDE_M: f64 = 100.0;

    /// Walking along the OpenStreetMap pedestrian network.
    #[derive(Debug, Clone)]
    pub struct NetworkWalk {
        network: Arc<WalkNetwork>,
        max_offroad_distance_m: f64,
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
        pub fn new(network: Arc<WalkNetwork>, max_offroad_distance_m: f64) -> Self {
            Self {
                network,
                max_offroad_distance_m,
            }
        }

        pub fn max_offroad_distance_m(&self) -> f64 {
            self.max_offroad_distance_m
        }

        pub(crate) fn network(&self) -> Arc<WalkNetwork> {
            Arc::clone(&self.network)
        }

        fn snap(&self, coordinates: Coordinates) -> Option<(u32, f64)> {
            self.network.nearest_node(coordinates, MAX_SNAP_DISTANCE_M)
        }

        /// Whether walks from the point go along the network (it is close enough to snap to it).
        pub(super) fn is_on_network(&self, coordinates: Coordinates) -> bool {
            self.snap(coordinates).is_some()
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

/// Comparison of the isochrone areas walked along the network and in a straight line, for tests.
/// A walk along the network is never shorter than the straight line, so from the same or earlier
/// reached points, the area along the network lies inside the area in a straight line.
#[cfg(all(test, feature = "walk-network"))]
pub(crate) mod network_vs_straight_line {
    use chrono::Duration;
    use geo::{Area, BooleanOps, Contains, MultiPolygon, Point};
    use hrdf_parser::Coordinates;

    use super::WalkModel;
    use crate::isochrone::{
        circles, contour_line,
        utils::{lv95_to_wgs84, multi_polygon_to_lv95},
    };

    const GRID_SIDE_M: f64 = 100.0;

    /// Walk times are truncated to whole seconds, twice along the network (to the node, then to
    /// the cell) and once in a straight line.
    const ROUNDING: Duration = Duration::seconds(2);

    const NUM_CIRCLE_POINTS: usize = 64;

    /// Along a side of a 64-gon, a circle is cut by at most 1 - cos(pi / 64) = 0.12% of its
    /// radius. Cells reached this long before the limit (less the rounding) are inside the
    /// circles by more than that for walks up to 7.4 km (110 min).
    const CIRCLE_MARGIN: Duration = Duration::seconds(10);

    /// The contour grids of the areas walked along the network and in a straight line, on the
    /// same cells, with the points the straight-line area is walked from.
    pub struct GridsOnSameCells {
        network: Vec<(Coordinates, Duration)>,
        straight_line: Vec<(Coordinates, Duration)>,
        straight_line_reached: Vec<(Coordinates, Duration)>,
        num_points_x: usize,
        num_points_y: usize,
        min_point: (f64, f64),
        time_limit: Duration,
    }

    impl GridsOnSameCells {
        /// `network_reached` and `straight_line_reached`: the points (LV95) reached in each walk
        /// model (the origin and the stops), with their durations.
        pub fn new(
            walk: &WalkModel,
            network_reached: Vec<(Coordinates, Duration)>,
            straight_line_reached: Vec<(Coordinates, Duration)>,
            time_limit: Duration,
        ) -> Self {
            assert!(walk.is_network());
            let network = walk.area_points(network_reached, time_limit);
            let straight_line =
                WalkModel::StraightLine.area_points(straight_line_reached.clone(), time_limit);
            let ((a0, b0), (a1, b1)) = network.bounding_box(time_limit);
            let ((c0, d0), (c1, d1)) = straight_line.bounding_box(time_limit);
            let bounding_box =
                walk.align_bounding_box(((a0.min(c0), b0.min(d0)), (a1.max(c1), b1.max(d1))));
            let (network, num_points_x, num_points_y, _) =
                network.grid(bounding_box, time_limit, GRID_SIDE_M, 0);
            let (straight_line, ..) = straight_line.grid(bounding_box, time_limit, GRID_SIDE_M, 0);
            assert_eq!(network.len(), straight_line.len());
            Self {
                network,
                straight_line,
                straight_line_reached,
                num_points_x,
                num_points_y,
                min_point: bounding_box.0,
                time_limit,
            }
        }

        fn band(&self, grid: &[(Coordinates, Duration)], band: Duration) -> MultiPolygon {
            contour_line::get_polygons(
                grid,
                self.num_points_x,
                self.num_points_y,
                self.min_point,
                band,
                GRID_SIDE_M,
            )
        }

        /// Number of cells reached within `band` along the network and in a straight line.
        pub fn num_reached(&self, band: Duration) -> (usize, usize) {
            let count =
                |grid: &[(Coordinates, Duration)]| grid.iter().filter(|(_, d)| *d <= band).count();
            (count(&self.network), count(&self.straight_line))
        }

        /// Areas in m² of `band` along the network and in a straight line.
        pub fn band_areas(&self, band: Duration) -> (f64, f64) {
            let area = |grid| multi_polygon_to_lv95(&self.band(grid, band)).unsigned_area();
            (area(&self.network), area(&self.straight_line))
        }

        /// Cells reached along the network before they are in a straight line (beyond the
        /// rounding), with both durations. Cells not reached within the limit are in no band,
        /// and their times are not comparable: beyond its search radius, a grid gives twice the
        /// limit.
        pub fn cells_reached_earlier_along_network(
            &self,
        ) -> Vec<(Coordinates, Duration, Duration)> {
            self.network
                .iter()
                .zip(&self.straight_line)
                .filter(|&(&(_, network), &(_, straight_line))| {
                    network <= self.time_limit && network < straight_line - ROUNDING
                })
                .map(|(&(cell, network), &(_, straight_line))| (cell, network, straight_line))
                .collect()
        }

        /// Area in m² of `band` along the network outside the same band in a straight line.
        pub fn network_band_area_outside_straight_line(&self, band: Duration) -> f64 {
            let network = self.band(&self.network, band);
            let straight_line = self.band(&self.straight_line, band + ROUNDING);
            multi_polygon_to_lv95(&network.difference(&straight_line)).unsigned_area()
        }

        /// Cells reached along the network well within `band` (see [`CIRCLE_MARGIN`]) that lie
        /// outside the straight-line circles of `band`, drawn with 64 points.
        pub fn network_cells_outside_circles(
            &self,
            band: Duration,
        ) -> Vec<(Coordinates, Duration)> {
            let circles = circles::get_polygons(
                &self.straight_line_reached,
                band,
                Duration::zero(),
                NUM_CIRCLE_POINTS,
                0,
            );
            self.network
                .iter()
                .copied()
                .filter(|&(_, duration)| duration <= band - CIRCLE_MARGIN)
                .filter(|&(cell, _)| {
                    let (x, y) = lv95_to_wgs84(cell.easting().unwrap(), cell.northing().unwrap());
                    !circles.contains(&Point::new(x, y))
                })
                .collect()
        }
    }
}

#[cfg(all(test, feature = "walk-network"))]
mod tests {
    use std::sync::Arc;

    use chrono::Duration;
    use geo::{MultiPolygon, Polygon};
    use hrdf_parser::{CoordinateSystem, Coordinates};
    use rand::{RngExt, SeedableRng, rngs::StdRng};
    use rustc_hash::FxHashMap;

    use super::{network_vs_straight_line::GridsOnSameCells, *};
    use crate::isochrone::utils::distance_between_2_points;
    use crate::walk_network::{CoverageArea, path_network, ways_network};

    fn at(x: f64, y: f64) -> Coordinates {
        Coordinates::new(CoordinateSystem::LV95, 2_600_000.0 + x, 1_200_000.0 + y)
    }

    /// Walking along a path, with data in a rectangle (see [`walk_with_data_in`]).
    fn path_walk(path: &[Coordinates], data: (f64, f64, f64, f64)) -> WalkModel {
        walk_with_data_in(path_network(path), data)
    }

    /// Walking along `network`, with data in the rectangle `[x0, x1] x [y0, y1]` (relative to
    /// [`at`]), widened by 50 m so that the 1 km cells it bounds are entirely inside.
    fn walk_with_data_in(
        network: crate::WalkNetwork,
        (x0, y0, x1, y1): (f64, f64, f64, f64),
    ) -> WalkModel {
        let (x0, y0) = (2_600_000.0 + x0 - 50.0, 1_200_000.0 + y0 - 50.0);
        let (x1, y1) = (2_600_000.0 + x1 + 50.0, 1_200_000.0 + y1 + 50.0);
        let data: MultiPolygon = vec![Polygon::new(
            vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0, y0)].into(),
            vec![],
        )]
        .into();
        let network = network.with_coverage(CoverageArea::from_polygon(&data));
        WalkModel::Network(NetworkWalk::new(
            Arc::new(network),
            DEFAULT_MAX_OFFROAD_DISTANCE_M,
        ))
    }

    /// The time in minutes at which each point is reached, from the contour grid of the area
    /// walked from `reached`.
    fn grid_minutes(
        walk: &WalkModel,
        reached: Vec<(Coordinates, Duration)>,
        time_limit: Duration,
    ) -> impl Fn(Coordinates) -> f64 {
        let area = walk.area_points(reached, time_limit);
        let bounding_box = area.bounding_box(time_limit);
        let (grid, _, _, _) = area.grid(bounding_box, time_limit, 100.0, 1);
        move |point| {
            grid.iter()
                .min_by(|(a, _), (b, _)| {
                    crate::isochrone::utils::distance_between_2_points(*a, point).total_cmp(
                        &crate::isochrone::utils::distance_between_2_points(*b, point),
                    )
                })
                .map(|(_, duration)| duration.num_seconds() as f64 / 60.0)
                .unwrap()
        }
    }

    /// Minutes to walk `meters` where the network has no data.
    fn minutes_beyond(meters: f64) -> f64 {
        meters * BEYOND_NETWORK_DETOUR / 4000.0 * 60.0
    }

    #[test]
    fn the_area_follows_the_network_where_it_has_data_and_straight_lines_beyond() {
        // A path going east from the stop, with data only in the four 1 km cells east of it.
        let path: Vec<_> = (0..=20).map(|i| at(100.0 * i as f64, 0.0)).collect();
        let walk = path_walk(&path, (0.0, -1000.0, 2000.0, 1000.0));
        let time_at = grid_minutes(
            &walk,
            vec![(at(0.0, 0.0), Duration::zero())],
            Duration::minutes(30),
        );

        // Where the network has data: along the path, and not within the limit 500 m away from it.
        assert!((time_at(at(1000.0, 0.0)) - 15.0).abs() < 0.5);
        assert!(time_at(at(1000.0, 500.0)) > 30.0);
        // Beyond it: from the stop, 1 km west and 1.12 km north-west, with the detour.
        assert!((time_at(at(-1000.0, 0.0)) - minutes_beyond(1000.0)).abs() < 0.5);
        assert!((time_at(at(-500.0, 1000.0)) - minutes_beyond(1118.0)).abs() < 0.5);
    }

    #[test]
    fn beyond_the_network_the_walk_goes_on_from_where_it_leaves_the_network() {
        // Data in [0, 5000] x [-2000, 2000]. The stop is in the middle of it, more than a cell
        // away from its edge, on a path going east and leaving it at 5000 m.
        let path: Vec<_> = (25..=55).map(|i| at(100.0 * i as f64, 0.0)).collect();
        let walk = path_walk(&path, (0.0, -2000.0, 5000.0, 2000.0));
        let time_at = grid_minutes(
            &walk,
            vec![(at(2500.0, 0.0), Duration::zero())],
            Duration::minutes(60),
        );

        // 2.5 km north of the stop, beyond the data: not from the stop, but 1.5 km along the
        // path to the first cell at the edge of the data (22.5 min), then 2.92 km on.
        assert!((time_at(at(2500.0, 2500.0)) - (22.5 + minutes_beyond(2915.0))).abs() < 1.0);
        // East, past the end of the data: 3 km along the path (45 min), then 500 m on.
        assert!((time_at(at(6000.0, 0.0)) - (45.0 + minutes_beyond(500.0))).abs() < 1.0);
        // 100 m inside the data, 1.9 km from the path: the same walk from the edge, 2.42 km,
        // fading in.
        let fade_in = fade_in_time(100.0).unwrap().num_seconds() as f64 / 60.0;
        assert!(
            (time_at(at(2500.0, 1900.0)) - (22.5 + minutes_beyond(2421.0) + fade_in)).abs() < 1.0
        );
    }

    #[test]
    fn walks_fade_into_the_network_area_within_a_cell() {
        assert_eq!(fade_in_time(0.0), Some(Duration::zero()));
        // 500 m / (1 - 0.5) = 1 km, 15 min at 4 km/h.
        assert_eq!(fade_in_time(500.0), Some(Duration::minutes(15)));
        assert!(fade_in_time(900.0).unwrap() > Duration::minutes(2 * 60));
        assert_eq!(fade_in_time(1000.0), None);
    }

    #[test]
    fn walks_from_beyond_the_network_go_on_where_it_has_data() {
        // Data in [0, 2000] x [-1000, 1000], with a path along its southern edge. The stop is
        // 500 m west of the data, far from the path.
        let path: Vec<_> = (0..=20).map(|i| at(100.0 * i as f64, -900.0)).collect();
        let walk = path_walk(&path, (0.0, -1000.0, 2000.0, 1000.0));
        let time_at = grid_minutes(
            &walk,
            vec![(at(-500.0, 500.0), Duration::zero())],
            Duration::minutes(60),
        );

        // The walk from the stop reaches as far into the data as beyond it, so the area around
        // the stop is a whole disk, not cut where the data begins.
        assert!((time_at(at(-1500.0, 500.0)) - minutes_beyond(1000.0)).abs() < 0.5);
        assert!((time_at(at(500.0, 500.0)) - minutes_beyond(1000.0)).abs() < 0.5);
        assert!((time_at(at(1500.0, 500.0)) - minutes_beyond(2000.0)).abs() < 0.5);
    }

    /// Streets every 300 m over `[-3000, 3000]²` (relative to [`at`]), with data in the western
    /// half only. A lake of 900 m radius around (900, 900) has no nodes, so walks go around it,
    /// and the street at y = -1500 is steps, walked at half speed.
    fn street_grid_walk() -> WalkModel {
        let lake = at(900.0, 900.0);
        let id = |i: i64, j: i64| (i + 10) * 21 + (j + 10);
        let coordinates: FxHashMap<i64, Coordinates> = (-10..=10)
            .flat_map(|i| (-10..=10).map(move |j| (i, j)))
            .map(|(i, j)| (id(i, j), at(300.0 * i as f64, 300.0 * j as f64)))
            .filter(|&(_, c)| distance_between_2_points(c, lake) > 900.0)
            .collect();
        let ways: Vec<_> = (-10..=10)
            .flat_map(|k| {
                let speed_factor = if k == -5 { 0.5 } else { 1.0 };
                [
                    ((-10..=10).map(|i| id(i, k)).collect(), speed_factor),
                    ((-10..=10).map(|j| id(k, j)).collect(), 1.0),
                ]
            })
            .collect();
        walk_with_data_in(
            ways_network(&coordinates, &ways),
            (-3000.0, -3000.0, 0.0, 3000.0),
        )
    }

    /// Reached points in `[-4000, 4000]²` (relative to [`at`]) reached within 40 min: on the
    /// streets, in the lake (not on the network) and beyond the streets.
    fn random_reached_points(seed: u64) -> Vec<(Coordinates, Duration)> {
        let mut rng = StdRng::seed_from_u64(seed);
        (0..25)
            .map(|_| {
                let x = rng.random_range(-4000.0..4000.0);
                let y = rng.random_range(-4000.0..4000.0);
                (at(x, y), Duration::seconds(rng.random_range(0..40 * 60)))
            })
            .collect()
    }

    const SEEDS: std::ops::Range<u64> = 0..5;
    const TIME_LIMIT_MINUTES: i64 = 45;

    fn bands() -> impl Iterator<Item = Duration> {
        (1..=TIME_LIMIT_MINUTES / 15).map(|i| Duration::minutes(15 * i))
    }

    /// The grids of the area walked from the same points along the street grid and in a
    /// straight line.
    fn street_grids(seed: u64) -> GridsOnSameCells {
        let reached = random_reached_points(seed);
        GridsOnSameCells::new(
            &street_grid_walk(),
            reached.clone(),
            reached,
            Duration::minutes(TIME_LIMIT_MINUTES),
        )
    }

    #[test]
    fn network_grid_cells_are_never_reached_before_straight_line_ones() {
        for seed in SEEDS {
            let grids = street_grids(seed);
            let earlier = grids.cells_reached_earlier_along_network();
            assert!(
                earlier.is_empty(),
                "seed {seed}: {} cells reached earlier along the network (cell, network, straight line): {:?}",
                earlier.len(),
                &earlier[..earlier.len().min(5)]
            );
            let (network, straight_line) = grids.num_reached(Duration::minutes(TIME_LIMIT_MINUTES));
            assert!(
                0 < network && network < straight_line,
                "seed {seed}: {network} cells reached along the network, {straight_line} in a straight line"
            );
        }
    }

    #[test]
    fn network_bands_lie_inside_straight_line_bands() {
        for seed in SEEDS {
            let grids = street_grids(seed);
            for band in bands() {
                let outside = grids.network_band_area_outside_straight_line(band);
                assert!(
                    outside < 1.0,
                    "seed {seed}, band {} min: {outside:.0} m² along the network outside the straight line",
                    band.num_minutes()
                );
            }
        }
    }

    #[test]
    fn network_cells_lie_inside_straight_line_circles() {
        for seed in SEEDS {
            let grids = street_grids(seed);
            for band in bands() {
                let outside = grids.network_cells_outside_circles(band);
                assert!(
                    outside.is_empty(),
                    "seed {seed}, band {} min: {} cells reached along the network outside the circles: {:?}",
                    band.num_minutes(),
                    outside.len(),
                    &outside[..outside.len().min(5)]
                );
            }
        }
    }
}
