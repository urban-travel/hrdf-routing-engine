use chrono::Duration;
use contour::ContourBuilder;
use geo::{BooleanOps, MapCoordsInPlace, MultiPolygon};
use hrdf_parser::{CoordinateSystem, Coordinates};
use kd_tree::{KdPoint, KdTree};
use orx_parallel::*;

use super::{
    constants::WALKING_SPEED_IN_KILOMETERS_PER_HOUR,
    utils::{distance_between_2_points, distance_to_time, lv95_to_wgs84},
};

pub fn create_grid(
    data: &[(Coordinates, Duration)],
    bounding_box: ((f64, f64), (f64, f64)),
    time_limit: Duration,
    search_radius: f64,
    dx: f64,
    num_threads: usize,
) -> (Vec<(Coordinates, Duration)>, usize, usize, f64) {
    create_mixed_grid(
        &[GridPoints {
            points: data,
            search_radius,
            detour: 1.0,
        }],
        |_| vec![(0, Duration::zero())],
        bounding_box,
        time_limit,
        dx,
        num_threads,
    )
}

/// Points from which the time of a grid cell is computed: the earliest arrival, walking from any
/// of the points within `search_radius` of the cell. The walk is `detour` times as long as the
/// straight line.
#[derive(Debug, Clone, Copy)]
pub struct GridPoints<'a> {
    pub points: &'a [(Coordinates, Duration)],
    pub search_radius: f64,
    pub detour: f64,
}

/// Like [`create_grid`], but the time of each cell is the earliest from the points of the
/// sources `sources_of(cell)`, each given with an extra time added to its walks.
pub fn create_mixed_grid(
    sources: &[GridPoints],
    sources_of: impl Fn(Coordinates) -> Vec<(usize, Duration)> + Sync,
    bounding_box: ((f64, f64), (f64, f64)),
    time_limit: Duration,
    dx: f64,
    num_threads: usize,
) -> (Vec<(Coordinates, Duration)>, usize, usize, f64) {
    let dist_x = bounding_box.1.0 - bounding_box.0.0;
    let dist_y = bounding_box.1.1 - bounding_box.0.1;
    let max = dist_x.max(dist_y);
    println!("dist_x = {dist_x}, dist_y = {dist_y}, max = {max}, dx = {dx}");

    let num_points_x = ((bounding_box.1.0 - bounding_box.0.0) / dx).ceil() as usize;
    let num_points_y = ((bounding_box.1.1 - bounding_box.0.1) / dx).ceil() as usize;
    println!("num_points_x = {num_points_x}, num_points_y = {num_points_y}");

    let trees: Vec<_> = sources
        .iter()
        .map(|source| {
            KdTree::build_by_ordered_float(
                source
                    .points
                    .iter()
                    .map(|&(coord, duration)| MyPoint {
                        point: [
                            coord.easting().expect("Wrong coordinate system"),
                            coord.northing().expect("Wrong coordinate system"),
                        ],
                        coord,
                        duration,
                    })
                    .collect(),
            )
        })
        .collect();

    let grid = (0..num_points_y)
        .into_par()
        .num_threads(num_threads)
        .flat_map(|y| {
            let mut result = Vec::new();
            let y = bounding_box.0.1 + dx * y as f64;

            for x in 0..num_points_x {
                let x = bounding_box.0.0 + dx * x as f64;

                let coord = Coordinates::new(CoordinateSystem::LV95, x, y);
                let position = [
                    coord.easting().expect("Wrong coordinate system"),
                    coord.northing().expect("Wrong coordinate system"),
                ];

                let duration = sources_of(coord)
                    .into_iter()
                    .flat_map(|(source, extra)| {
                        let detour = sources[source].detour;
                        trees[source]
                            .within_radius(&position, sources[source].search_radius)
                            .into_iter()
                            .map(move |point| {
                                let distance = distance_between_2_points(coord, point.coord());

                                point.duration()
                                    + extra
                                    + distance_to_time(
                                        distance * detour,
                                        WALKING_SPEED_IN_KILOMETERS_PER_HOUR,
                                    )
                            })
                    })
                    // Unreached cells, and cells reached only far past the limit (e.g. by long
                    // straight-line walks), all take twice the limit, so one of them cannot
                    // outweigh the others when grids are averaged.
                    .fold(time_limit * 2, Duration::min);

                result.push((coord, duration));
            }

            result
        })
        .collect::<Vec<(Coordinates, Duration)>>();

    (grid, num_points_x, num_points_y, dx)
}

pub fn get_polygons(
    grid: &[(Coordinates, Duration)],
    num_points_x: usize,
    num_points_y: usize,
    min_point: (f64, f64),
    time_limit: Duration,
    dx: f64,
) -> MultiPolygon {
    let values: Vec<_> = grid
        .iter()
        .map(
            |&(_, duration)| {
                if duration <= time_limit { 1.0 } else { 0.0 }
            },
        )
        .collect();

    let contour_builder = ContourBuilder::new(num_points_x, num_points_y, true);
    let contours = contour_builder.contours(&values, &[0.5]).unwrap();

    contours
        .into_iter()
        .map(|c| {
            let (mut poly, _) = c.into_inner();
            // The contour crate places value i at pixel center i + 0.5, while the grid computed
            // value i at min_point + dx * i: subtract the half pixel to put contours back on it.
            poly.map_coords_in_place(|c| {
                geo::Coord::from(lv95_to_wgs84(
                    min_point.0 + dx * (c.x - 0.5),
                    min_point.1 + dx * (c.y - 0.5),
                ))
            });
            poly
        })
        .fold(MultiPolygon::new(vec![]), |res, p| res.union(&p))
}

#[derive(Debug)]
struct MyPoint {
    point: [f64; 2],
    coord: Coordinates,
    duration: Duration,
}

impl KdPoint for MyPoint {
    type Scalar = f64;
    type Dim = typenum::U2;

    fn at(&self, k: usize) -> f64 {
        self.point[k]
    }
}

impl MyPoint {
    pub fn coord(&self) -> Coordinates {
        self.coord
    }

    pub fn duration(&self) -> Duration {
        self.duration
    }
}
