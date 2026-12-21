use std::{sync::Arc, time::Instant};

use chrono::Duration;
use hrdf_parser::{CoordinateSystem, Coordinates, Model};
use tokio::sync::OnceCell;

use crate::{
    DEFAULT_MAX_OFFROAD_DISTANCE_M, DEFAULT_MAX_START_WALK_MINUTES, IsochroneArgs, NetworkWalk,
    SWITZERLAND_PBF_URL, WalkModel, WalkNetwork,
    isochrone::{
        unique_coordinates_from_routes, unique_coordinates_from_routes_reverse,
        utils::wgs84_to_lv95,
    },
    routing::{Route, compute_routes_from_origin, compute_routes_to_destination},
    shared_hrdf_2025,
    utils::create_date_time,
    walk::network_vs_straight_line::GridsOnSameCells,
};

static NETWORK: OnceCell<Arc<WalkNetwork>> = OnceCell::const_new();

async fn network() -> Arc<WalkNetwork> {
    NETWORK
        .get_or_init(|| async {
            Arc::new(
                WalkNetwork::try_new(SWITZERLAND_PBF_URL, false, None)
                    .await
                    .unwrap(),
            )
        })
        .await
        .clone()
}

async fn network_walk() -> WalkModel {
    WalkModel::Network(NetworkWalk::new(
        network().await,
        DEFAULT_MAX_OFFROAD_DISTANCE_M,
    ))
}

fn lv95(latitude: f64, longitude: f64) -> Coordinates {
    let (easting, northing) = wgs84_to_lv95(latitude, longitude);
    Coordinates::new(CoordinateSystem::LV95, easting, northing)
}

const BERN: (f64, f64) = (46.948, 7.439);
const GENEVA: (f64, f64) = (46.20956654, 6.13536);
/// A mountain village with few stops within a short walk.
const EVOLENE: (f64, f64) = (46.1125, 7.4945);
const ORIGINS: [(&str, (f64, f64)); 3] = [("Bern", BERN), ("Genève", GENEVA), ("Evolène", EVOLENE)];
const TIME_LIMITS_MINUTES: [i64; 2] = [30, 60];

/// Routes from (or, in `reverse`, to) the point, departing (arriving) at `at`, starting (ending)
/// at every stop within walking distance in the time limit (no `num_starting_points` fill).
/// Each walk model ranks its `num_starting_points` closest stops by its own walk time, on
/// purpose: the network then avoids e.g. a stop across a river. So with that fill the network
/// may start from a stop the straight line leaves out, and its isochrone need not lie inside.
fn routes_from_every_walkable_stop(
    hrdf: &hrdf_parser::Hrdf,
    walk: &WalkModel,
    (latitude, longitude): (f64, f64),
    at: chrono::NaiveDateTime,
    time_limit: Duration,
    reverse: bool,
) -> Vec<Route> {
    let compute = if reverse {
        compute_routes_to_destination
    } else {
        compute_routes_from_origin
    };
    compute(
        hrdf, walk, latitude, longitude, at, time_limit, 0, time_limit, 0, 10, false,
    )
}

fn bern_args(time_limit: Duration) -> IsochroneArgs {
    IsochroneArgs {
        latitude: BERN.0,
        longitude: BERN.1,
        departure_at: create_date_time(2025, 6, 17, 8, 0),
        time_limit,
        interval: Duration::minutes(10),
        max_num_explorable_connections: 10,
        num_starting_points: 5,
        max_start_walk: Duration::minutes(DEFAULT_MAX_START_WALK_MINUTES),
        verbose: false,
    }
}

#[test_log::test(tokio::test)]
#[ignore = "requires downloading external HRDF data and the OSM extract of Switzerland"]
async fn walking_around_lake_zurich_takes_much_longer_than_a_straight_line() {
    let network = network().await;
    // Tiefenbrunnen (east shore) and Wollishofen (west shore) face each other across the lake.
    let tiefenbrunnen = lv95(47.35027, 8.56130);
    let wollishofen = lv95(47.34797, 8.53315);
    let straight_line_m =
        crate::isochrone::utils::distance_between_2_points(tiefenbrunnen, wollishofen);

    let (from, from_snap) = network.nearest_node(tiefenbrunnen, 100.0).unwrap();
    let (to, to_snap) = network.nearest_node(wollishofen, 100.0).unwrap();
    let costs = network.graph().bounded_multi_source(&[(from, 0)], 200_000);
    let network_m = (costs[&to] as f64) / 10.0 + from_snap + to_snap;
    log::info!("straight line {straight_line_m:.0} m, along the network {network_m:.0} m");

    assert!(
        network_m > 1.5 * straight_line_m,
        "walk along the network ({network_m:.0} m) should go around the lake ({straight_line_m:.0} m)"
    );
}

#[test_log::test(tokio::test)]
#[ignore = "requires downloading external HRDF data and the OSM extract of Switzerland"]
async fn network_access_walks_are_never_shorter_than_straight_line_walks() {
    let hrdf = shared_hrdf_2025().await;
    let walk = network_walk().await;
    let time_limit = Duration::minutes(20);

    for (latitude, longitude) in [BERN, GENEVA] {
        let straight: rustc_hash::FxHashMap<i32, Duration> = WalkModel::StraightLine
            .access_stops(hrdf.data_storage(), latitude, longitude, time_limit)
            .into_iter()
            .map(|(stop, walk)| (stop.id(), walk))
            .collect();
        let along_network = walk.access_stops(hrdf.data_storage(), latitude, longitude, time_limit);

        assert!(!along_network.is_empty());
        log::info!(
            "({latitude}, {longitude}): {} stops in a straight line, {} along the network",
            straight.len(),
            along_network.len()
        );
        for (stop, network_walk) in along_network {
            let straight_walk = straight
                .get(&stop.id())
                .unwrap_or_else(|| panic!("stop {} only reachable along the network", stop.id()));
            // Haversine and LV95 distances differ slightly (< 0.1%).
            assert!(
                network_walk.num_seconds() as f64
                    >= straight_walk.num_seconds() as f64 * 0.999 - 1.0,
                "stop {}: {network_walk} along the network < {straight_walk} in a straight line",
                stop.id()
            );
        }
    }
}

#[test_log::test(tokio::test)]
#[ignore = "requires downloading external HRDF data and the OSM extract of Switzerland"]
async fn network_routes_may_start_and_end_with_a_footpath() {
    let hrdf = shared_hrdf_2025().await;
    let walk = network_walk().await;
    let args = bern_args(Duration::minutes(45));

    let routes = compute_routes_from_origin(
        &hrdf,
        &walk,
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
    // The synthetic route of the origin point itself is a single walking section.
    let journeys: Vec<_> = routes
        .iter()
        .filter(|r| r.sections().iter().any(|s| !s.is_walking_trip()))
        .collect();
    let starts = journeys
        .iter()
        .filter(|r| r.sections().first().unwrap().is_walking_trip())
        .count();
    let ends = journeys
        .iter()
        .filter(|r| r.sections().last().unwrap().is_walking_trip())
        .count();
    log::info!(
        "{} journeys: {starts} start and {ends} end with a footpath",
        journeys.len()
    );
    assert!(starts > 0, "no journey starts with a footpath");
    assert!(ends > 0, "no journey ends with a footpath");
}

#[test_log::test(tokio::test)]
#[ignore = "requires downloading external HRDF data and the OSM extract of Switzerland"]
async fn every_stop_within_a_short_walk_is_a_starting_stop_in_both_walk_models() {
    let hrdf = shared_hrdf_2025().await;
    let num_starting_points = 5;
    let max_start_walk = Duration::minutes(DEFAULT_MAX_START_WALK_MINUTES);

    for walk in [network_walk().await, WalkModel::StraightLine] {
        let stops = walk.starting_stops(
            hrdf.data_storage(),
            BERN.0,
            BERN.1,
            Duration::minutes(30),
            num_starting_points,
            max_start_walk,
        );
        let model = if walk.is_network() {
            "network"
        } else {
            "straight line"
        };
        let ids: Vec<i32> = stops.iter().map(|(stop, _)| stop.id()).collect();
        log::info!("{model}: {} starting stops: {ids:?}", ids.len());
        // Bern station (8507000) is 100 m from the origin. Along the network, five bus and tram
        // stops are closer to walk to, but it is within the short walk.
        assert!(
            ids.contains(&8507000),
            "{model}: Bern station is not a starting stop"
        );
        assert!(ids.len() >= num_starting_points);
        assert!(
            stops
                .iter()
                .skip(num_starting_points)
                .all(|(_, walk)| *walk <= max_start_walk)
        );
    }
}

/// The earliest route reaching each stop, by stop id, with its duration since `departure_at`.
fn earliest_route_by_stop(
    routes: &[Route],
    departure_at: chrono::NaiveDateTime,
) -> rustc_hash::FxHashMap<i32, (Duration, &Route)> {
    let mut earliest = rustc_hash::FxHashMap::default();
    for route in routes {
        let stop_id = route.sections().last().unwrap().arrival_stop_id();
        let duration = route.arrival_at() - departure_at;
        let entry = earliest.entry(stop_id).or_insert((duration, route));
        if duration < entry.0 {
            *entry = (duration, route);
        }
    }
    earliest
}

/// The sections of a route, one per line, for failure reports.
fn describe(route: &Route, data_storage: &hrdf_parser::DataStorage) -> String {
    route
        .sections()
        .iter()
        .map(|section| {
            let time = |t: Option<chrono::NaiveDateTime>| {
                t.map_or("?".to_string(), |t| t.format("%H:%M:%S").to_string())
            };
            format!(
                "    {} {} -> {} {} ({})",
                time(section.departure_at()),
                section.departure_stop_name(data_storage),
                time(section.arrival_at()),
                section.arrival_stop_name(data_storage),
                if section.is_walking_trip() {
                    "walk".to_string()
                } else {
                    format!("{:?}", section.transport())
                },
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test_log::test(tokio::test)]
#[ignore = "requires downloading external HRDF data and the OSM extract of Switzerland"]
async fn straight_line_routes_reach_every_stop_no_later_than_network_routes() {
    let hrdf = shared_hrdf_2025().await;
    let data_storage = hrdf.data_storage();
    let walk = network_walk().await;
    let departure_at = create_date_time(2025, 6, 17, 8, 0);

    let mut later = Vec::new();
    for (name, origin @ (latitude, longitude)) in ORIGINS {
        for time_limit in TIME_LIMITS_MINUTES.map(Duration::minutes) {
            let routes = |walk: &WalkModel| {
                let started = Instant::now();
                let routes = routes_from_every_walkable_stop(
                    &hrdf,
                    walk,
                    origin,
                    departure_at,
                    time_limit,
                    false,
                );
                (routes, started.elapsed())
            };
            let (straight_routes, straight_time) = routes(&WalkModel::StraightLine);
            let (network_routes, network_time) = routes(&walk);
            let straight = earliest_route_by_stop(&straight_routes, departure_at);
            let along_network = earliest_route_by_stop(&network_routes, departure_at);
            let num_starting_stops = |walk: &WalkModel| {
                walk.starting_stops(data_storage, latitude, longitude, time_limit, 0, time_limit)
                    .len()
            };
            log::info!(
                "{name}, {} min: from {} starting stops, {} stops reached in a straight line ({straight_time:.2?}); from {}, {} along the network ({network_time:.2?})",
                time_limit.num_minutes(),
                num_starting_stops(&WalkModel::StraightLine),
                straight.len(),
                num_starting_stops(&walk),
                along_network.len()
            );

            for (stop_id, (network_duration, network_route)) in &along_network {
                let straight_duration = straight.get(stop_id).map(|(d, _)| *d);
                if straight_duration.is_some_and(|d| d <= *network_duration) {
                    continue;
                }
                let straight_route = straight
                    .get(stop_id)
                    .map_or("    not reached".to_string(), |(_, r)| {
                        describe(r, data_storage)
                    });
                later.push(format!(
                    "{name}, {} min, stop {stop_id}: along the network in {network_duration}, in a straight line in {straight_duration:?}\n  along the network:\n{}\n  in a straight line:\n{straight_route}",
                    time_limit.num_minutes(),
                    describe(network_route, data_storage),
                ));
            }
        }
    }

    for report in &later {
        log::warn!("{report}");
    }
    assert!(
        later.is_empty(),
        "{} stops reached later (or not at all) in a straight line than along the network",
        later.len()
    );
}

/// Compares the isochrones walked along the network and in a straight line from (or, in
/// `reverse`, to) each origin, band by band, and returns the failed checks.
async fn network_isochrone_failures(reverse: bool) -> Vec<String> {
    let hrdf = shared_hrdf_2025().await;
    let walk = network_walk().await;
    let at = create_date_time(2025, 6, 17, if reverse { 9 } else { 8 }, 0);
    let reached = |routes: &[Route]| {
        if reverse {
            unique_coordinates_from_routes_reverse(routes, at)
        } else {
            unique_coordinates_from_routes(routes, at)
        }
    };

    let mut failures = Vec::new();
    for (name, origin) in ORIGINS {
        for time_limit in TIME_LIMITS_MINUTES.map(Duration::minutes) {
            let routes = |walk| {
                routes_from_every_walkable_stop(&hrdf, walk, origin, at, time_limit, reverse)
            };
            let grids = GridsOnSameCells::new(
                &walk,
                reached(&routes(&walk)),
                reached(&routes(&WalkModel::StraightLine)),
                time_limit,
            );
            let case = format!("{name}, {} min", time_limit.num_minutes());

            let earlier = grids.cells_reached_earlier_along_network();
            if !earlier.is_empty() {
                failures.push(format!(
                    "{case}: {} cells reached earlier along the network (cell, network, straight line), e.g. {:?}",
                    earlier.len(),
                    &earlier[..earlier.len().min(5)]
                ));
            }
            for band in (10..=time_limit.num_minutes())
                .step_by(10)
                .map(Duration::minutes)
            {
                let (network, straight_line) = grids.band_areas(band);
                log::info!(
                    "{case}, band {} min: {:.2} km² along the network, {:.2} km² in a straight line ({:.0}%)",
                    band.num_minutes(),
                    network / 1e6,
                    straight_line / 1e6,
                    100.0 * network / straight_line
                );
                let outside = grids.network_band_area_outside_straight_line(band);
                if outside >= 1.0 {
                    failures.push(format!(
                        "{case}, band {} min: {outside:.0} m² along the network outside the straight line",
                        band.num_minutes()
                    ));
                }
                let outside = grids.network_cells_outside_circles(band);
                if !outside.is_empty() {
                    failures.push(format!(
                        "{case}, band {} min: {} cells reached along the network outside the circles, e.g. {:?}",
                        band.num_minutes(),
                        outside.len(),
                        &outside[..outside.len().min(5)]
                    ));
                }
            }
        }
    }
    for failure in &failures {
        log::warn!("{failure}");
    }
    failures
}

#[test_log::test(tokio::test)]
#[ignore = "requires downloading external HRDF data and the OSM extract of Switzerland"]
async fn network_isochrones_lie_inside_straight_line_ones() {
    let failures = network_isochrone_failures(false).await;
    assert!(failures.is_empty(), "{} failed checks", failures.len());
}

#[test_log::test(tokio::test)]
#[ignore = "requires downloading external HRDF data and the OSM extract of Switzerland"]
async fn network_reverse_isochrones_lie_inside_straight_line_ones() {
    let failures = network_isochrone_failures(true).await;
    assert!(failures.is_empty(), "{} failed checks", failures.len());
}
