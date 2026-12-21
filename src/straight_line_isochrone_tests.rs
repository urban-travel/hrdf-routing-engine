use std::path::Path;

use chrono::{Duration, NaiveDateTime};
use geo::{Area, BooleanOps, Buffer, LineString, MultiPolygon, Polygon};
use hrdf_parser::{Coordinates, Hrdf};
use serde::{Deserialize, Serialize};

use crate::{
    DEFAULT_MAX_START_WALK_MINUTES, IsochroneArgs, IsochroneDisplayMode, ReverseIsochroneArgs,
    WalkModel,
    isochrone::{
        IsochroneMap, circles, compute_average_isochrones, compute_isochrones,
        compute_isochrones_reverse, compute_optimal_isochrones, unique_coordinates_from_routes,
        unique_coordinates_from_routes_reverse,
        utils::{distance_between_2_points, multi_polygon_to_lv95},
    },
    routing::{compute_routes_from_origin, compute_routes_to_destination},
    shared_hrdf_2025,
    utils::create_date_time,
};

type Ring = Vec<(f64, f64)>;

#[derive(Debug, Serialize, Deserialize)]
struct ReferenceOutput {
    /// Reached points (LV95) with their duration in seconds, sorted by position.
    points: Vec<(Coordinates, i64)>,
    /// Area per band in m².
    areas: Vec<f64>,
    /// Per band, per polygon: exterior ring then interior rings (WGS84 as stored).
    polygons: Vec<Vec<Vec<Ring>>>,
}

/// Two reached points are the same position if they are closer than this (meters, LV95).
/// JSON float parsing does not round-trip every `f64` exactly (~1e-10 m noise), while any real
/// change in walking behavior moves points by meters or changes their durations.
const SAME_POSITION_TOLERANCE_M: f64 = 1e-3;

fn sorted_points(data: Vec<(Coordinates, Duration)>) -> Vec<(Coordinates, i64)> {
    let mut points: Vec<_> = data
        .into_iter()
        .map(|(c, d)| (c, d.num_seconds()))
        .collect();
    points.sort_by(|(a, asec), (b, bsec)| {
        let (ae, an) = (a.easting().unwrap(), a.northing().unwrap());
        let (be, bn) = (b.easting().unwrap(), b.northing().unwrap());
        ae.total_cmp(&be)
            .then(an.total_cmp(&bn))
            .then(asec.cmp(bsec))
    });
    points
}

fn ring(ls: &LineString) -> Ring {
    ls.coords().map(|c| (c.x, c.y)).collect()
}

fn to_multi_polygon(polys: &[Vec<Ring>]) -> MultiPolygon {
    MultiPolygon::new(
        polys
            .iter()
            .map(|rings| {
                let mut it = rings.iter().map(|r| LineString::from(r.clone()));
                let ext = it.next().unwrap();
                Polygon::new(ext, it.collect())
            })
            .collect(),
    )
}

fn reference_output(points: Vec<(Coordinates, i64)>, map: &IsochroneMap) -> ReferenceOutput {
    ReferenceOutput {
        points,
        areas: map.compute_areas(),
        polygons: map
            .band_polygons()
            .into_iter()
            .map(|mp| {
                mp.iter()
                    .map(|p| {
                        std::iter::once(ring(p.exterior()))
                            .chain(p.interiors().iter().map(ring))
                            .collect()
                    })
                    .collect()
            })
            .collect(),
    }
}

fn assert_matches_reference(name: &str, actual: ReferenceOutput) {
    let path = format!("test_json/straight_line_{name}.json");
    if std::env::var("REGENERATE_STRAIGHT_LINE_REFS").is_ok() {
        std::fs::write(&path, serde_json::to_string(&actual).unwrap()).unwrap();
        eprintln!("Regenerated {path}");
        return;
    }
    assert!(
        Path::new(&path).exists(),
        "{path} missing; generate it with REGENERATE_STRAIGHT_LINE_REFS=1 on the reference code"
    );
    let expected: ReferenceOutput =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();

    // Every reached point must have a counterpart at the same position (within
    // SAME_POSITION_TOLERANCE_M) with exactly the same duration, and vice versa.
    assert_eq!(
        actual.points.len(),
        expected.points.len(),
        "{name}: number of reached points"
    );
    let mut matched = vec![false; expected.points.len()];
    let unmatched: Vec<_> = actual
        .points
        .iter()
        .filter(|(actual_coord, actual_secs)| {
            let counterpart = expected
                .points
                .iter()
                .enumerate()
                .filter(|(i, (_, expected_secs))| !matched[*i] && expected_secs == actual_secs)
                .map(|(i, (expected_coord, _))| {
                    (i, distance_between_2_points(*actual_coord, *expected_coord))
                })
                .filter(|(_, distance)| *distance <= SAME_POSITION_TOLERANCE_M)
                .min_by(|a, b| a.1.total_cmp(&b.1));
            match counterpart {
                Some((i, _)) => {
                    matched[i] = true;
                    false
                }
                None => true,
            }
        })
        .collect();
    assert!(
        unmatched.is_empty(),
        "{name}: {} reached points have no reference counterpart: {:?}",
        unmatched.len(),
        &unmatched[..unmatched.len().min(10)]
    );

    // Areas and geometry: identical up to floating point noise from union ordering.
    assert_eq!(actual.areas.len(), expected.areas.len(), "{name}: bands");
    for (i, (a, e)) in actual.areas.iter().zip(&expected.areas).enumerate() {
        assert!(
            (a - e).abs() <= e.abs() * 1e-9 + 1e-6,
            "{name}: band {i} area {a} != {e}"
        );
    }
    for (i, (a, e)) in actual.polygons.iter().zip(&expected.polygons).enumerate() {
        let a = to_multi_polygon(a);
        let e = to_multi_polygon(e);
        let e_area = multi_polygon_to_lv95(&e).unsigned_area();
        let diff = multi_polygon_to_lv95(&a.xor(&e)).unsigned_area();
        assert!(
            diff <= e_area * 1e-6 + 0.01,
            "{name}: band {i} symmetric difference {diff} m² (reference {e_area} m²)"
        );
    }
}

const BERN: (f64, f64) = (46.948, 7.439);
const GENEVA: (f64, f64) = (46.20956654, 6.13536);
/// A mountain village with few stops within a short walk.
const EVOLENE: (f64, f64) = (46.1125, 7.4945);

fn at() -> NaiveDateTime {
    create_date_time(2025, 6, 17, 8, 0)
}

fn forward_args((latitude, longitude): (f64, f64)) -> IsochroneArgs {
    IsochroneArgs {
        latitude,
        longitude,
        departure_at: at(),
        time_limit: Duration::minutes(30),
        interval: Duration::minutes(10),
        max_num_explorable_connections: 10,
        num_starting_points: 5,
        max_start_walk: Duration::minutes(DEFAULT_MAX_START_WALK_MINUTES),
        verbose: false,
    }
}

fn reverse_args((latitude, longitude): (f64, f64)) -> ReverseIsochroneArgs {
    ReverseIsochroneArgs {
        latitude,
        longitude,
        arrival_at: at(),
        time_limit: Duration::minutes(30),
        interval: Duration::minutes(10),
        max_num_explorable_connections: 10,
        num_starting_points: 5,
        max_start_walk: Duration::minutes(DEFAULT_MAX_START_WALK_MINUTES),
        verbose: false,
    }
}

fn forward_points(hrdf: &Hrdf, args: &IsochroneArgs) -> Vec<(Coordinates, i64)> {
    let routes = compute_routes_from_origin(
        hrdf,
        &WalkModel::StraightLine,
        args.latitude,
        args.longitude,
        args.departure_at,
        args.time_limit,
        args.num_starting_points,
        args.max_start_walk,
        0,
        args.max_num_explorable_connections,
        false,
    );
    sorted_points(unique_coordinates_from_routes(&routes, args.departure_at))
}

fn reverse_points(hrdf: &Hrdf, args: &ReverseIsochroneArgs) -> Vec<(Coordinates, i64)> {
    let routes = compute_routes_to_destination(
        hrdf,
        &WalkModel::StraightLine,
        args.latitude,
        args.longitude,
        args.arrival_at,
        args.time_limit,
        args.num_starting_points,
        args.max_start_walk,
        0,
        args.max_num_explorable_connections,
        false,
    );
    sorted_points(unique_coordinates_from_routes_reverse(
        &routes,
        args.arrival_at,
    ))
}

/// Checks that straight-line walking isochrones stay unchanged: the output of the isochrone
/// pipeline (reached stop data, band areas and band polygons) for a few fixed queries must stay
/// identical when the walk network is not active.
///
/// Regenerate (only on purpose!) with:
/// `REGENERATE_STRAIGHT_LINE_REFS=1 cargo test --release straight_line_isochrones_unchanged -- --ignored`
#[test_log::test(tokio::test)]
#[ignore = "requires downloading external HRDF data"]
async fn straight_line_isochrones_unchanged() {
    let hrdf = shared_hrdf_2025().await;
    let no_exclusion = MultiPolygon::new(vec![]);

    for (city_name, city) in [("bern", BERN), ("geneva", GENEVA)] {
        for (mode_name, mode) in [
            ("circles", IsochroneDisplayMode::Circles),
            ("contour", IsochroneDisplayMode::ContourLine),
        ] {
            let args = forward_args(city);
            let points = forward_points(&hrdf, &args);
            let map = compute_isochrones(
                &hrdf,
                &no_exclusion,
                &WalkModel::StraightLine,
                args,
                mode,
                0,
            );
            assert_matches_reference(
                &format!("forward_{city_name}_{mode_name}"),
                reference_output(points, &map),
            );

            let args = reverse_args(city);
            let points = reverse_points(&hrdf, &args);
            let map = compute_isochrones_reverse(
                &hrdf,
                &no_exclusion,
                &WalkModel::StraightLine,
                args,
                mode,
                0,
            );
            assert_matches_reference(
                &format!("reverse_{city_name}_{mode_name}"),
                reference_output(points, &map),
            );
        }
    }

    // Time-window modes (small window to keep the test fast).
    let delta = Duration::minutes(2);
    let map = compute_optimal_isochrones(
        &hrdf,
        &no_exclusion,
        &WalkModel::StraightLine,
        forward_args(BERN),
        delta,
        IsochroneDisplayMode::Circles,
        0,
    );
    assert_matches_reference("optimal_bern_circles", reference_output(vec![], &map));

    let map = compute_average_isochrones(
        &hrdf,
        &no_exclusion,
        &WalkModel::StraightLine,
        forward_args(BERN),
        delta,
        0,
    );
    assert_matches_reference("average_bern_contour", reference_output(vec![], &map));
}

/// Area in m² of a multi-polygon in WGS84.
fn area_m2(polygons: &MultiPolygon) -> f64 {
    multi_polygon_to_lv95(polygons).unsigned_area()
}

/// Compares the two straight-line drawings of the same reached points with the circles drawn with
/// 64 points (within 0.12% of the true circles): the contour grid, and the hexagons drawn in
/// production.
///
/// A grid cell is reached exactly when its center is inside the circles, and the contour runs
/// halfway between the centers, so the grid follows the circles within half a cell diagonal
/// (71 m), plus at most 5 m of the 64-gons (at 60 min). The hexagons are inscribed in the
/// circles: they miss 17.2% of an isolated circle (of its 64-gon), less where circles overlap.
#[test_log::test(tokio::test)]
#[ignore = "requires downloading external HRDF data"]
async fn straight_line_grid_follows_the_circles_within_a_cell_and_hexagons_lie_inside_them() {
    const GRID_MARGIN_M: f64 = 80.0;
    const MAX_HEXAGON_MISS: f64 = 0.175;
    let hrdf = shared_hrdf_2025().await;
    let no_exclusion = MultiPolygon::new(vec![]);

    for (name, origin) in [("Bern", BERN), ("Genève", GENEVA), ("Evolène", EVOLENE)] {
        for time_limit in [Duration::minutes(30), Duration::minutes(60)] {
            let args = IsochroneArgs {
                time_limit,
                ..forward_args(origin)
            };
            let routes = compute_routes_from_origin(
                &hrdf,
                &WalkModel::StraightLine,
                args.latitude,
                args.longitude,
                args.departure_at,
                args.time_limit,
                args.num_starting_points,
                args.max_start_walk,
                0,
                args.max_num_explorable_connections,
                false,
            );
            let points = unique_coordinates_from_routes(&routes, args.departure_at);
            let drawing = |mode| {
                compute_isochrones(
                    &hrdf,
                    &no_exclusion,
                    &WalkModel::StraightLine,
                    args.clone(),
                    mode,
                    0,
                )
            };
            let grid = drawing(IsochroneDisplayMode::ContourLine);
            let hexagons = drawing(IsochroneDisplayMode::Circles);

            for (band, (grid, hexagons)) in grid
                .band_polygons()
                .into_iter()
                .zip(hexagons.band_polygons())
                .enumerate()
            {
                let band = args.interval * (band as i32 + 1);
                let case = format!(
                    "{name}, {} min, band {} min",
                    time_limit.num_minutes(),
                    band.num_minutes()
                );
                let circles = circles::get_polygons(&points, band, Duration::zero(), 64, 0);
                let circles_area = area_m2(&circles);
                let compare = |drawing: &MultiPolygon| {
                    format!(
                        "{:.2} km² ({:+.1}%), {:.1}% beyond the circles, {:.1}% of the circles missed",
                        area_m2(drawing) / 1e6,
                        100.0 * (area_m2(drawing) / circles_area - 1.0),
                        100.0 * area_m2(&drawing.difference(&circles)) / circles_area,
                        100.0 * area_m2(&circles.difference(drawing)) / circles_area,
                    )
                };
                log::info!(
                    "{case}: 64-point circles {:.2} km²; grid {}; hexagons {}",
                    circles_area / 1e6,
                    compare(grid),
                    compare(hexagons),
                );

                let (grid_lv95, circles_lv95) =
                    (multi_polygon_to_lv95(grid), multi_polygon_to_lv95(&circles));
                let beyond = grid_lv95
                    .difference(&circles_lv95.buffer(GRID_MARGIN_M))
                    .unsigned_area();
                assert!(
                    beyond < 1.0,
                    "{case}: {beyond:.0} m² of the grid more than {GRID_MARGIN_M} m beyond the circles"
                );
                let missed = circles_lv95
                    .buffer(-GRID_MARGIN_M)
                    .difference(&grid_lv95)
                    .unsigned_area();
                assert!(
                    missed < 1.0,
                    "{case}: {missed:.0} m² of the circles more than {GRID_MARGIN_M} m inside missed by the grid"
                );
                let hexagons_beyond = area_m2(&hexagons.difference(&circles));
                assert!(
                    hexagons_beyond < 1e-4 * circles_area,
                    "{case}: {hexagons_beyond:.0} m² of the hexagons beyond the circles"
                );
                let hexagons_missed = area_m2(&circles.difference(hexagons));
                assert!(
                    hexagons_missed <= MAX_HEXAGON_MISS * circles_area,
                    "{case}: the hexagons miss {:.1}% of the circles",
                    100.0 * hexagons_missed / circles_area
                );
            }
        }
    }
}
