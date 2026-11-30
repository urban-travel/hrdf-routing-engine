use std::{sync::Arc, time::Instant};

use chrono::Duration;
use geo::MultiPolygon;
use hrdf_parser::{CoordinateSystem, Coordinates, Hrdf, Model};
use tokio::sync::OnceCell;

use crate::{
    DEFAULT_MAX_OFFROAD_DISTANCE_M, DEFAULT_MAX_START_WALK_MINUTES, IsochroneArgs,
    IsochroneDisplayMode, NetworkWalk, SWITZERLAND_PBF_URL, WalkModel, WalkNetwork,
    isochrone::{compute_isochrones, utils::wgs84_to_lv95},
    routing::compute_routes_from_origin,
    utils::create_date_time,
};

static HRDF: OnceCell<Arc<Hrdf>> = OnceCell::const_new();
static NETWORK: OnceCell<Arc<WalkNetwork>> = OnceCell::const_new();

async fn hrdf() -> Arc<Hrdf> {
    HRDF.get_or_init(|| async { Arc::new(Hrdf::try_from_year(2025, false, None).await.unwrap()) })
        .await
        .clone()
}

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
    let hrdf = hrdf().await;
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
    let hrdf = hrdf().await;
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
async fn network_isochrones_are_not_larger_than_straight_line_ones() {
    let hrdf = hrdf().await;
    let walk = network_walk().await;
    let no_exclusion = MultiPolygon::new(vec![]);

    for time_limit in [Duration::minutes(30), Duration::minutes(60)] {
        let started = Instant::now();
        let straight = compute_isochrones(
            &hrdf,
            &no_exclusion,
            &WalkModel::StraightLine,
            bern_args(time_limit),
            IsochroneDisplayMode::ContourLine,
            0,
        );
        let straight_time = started.elapsed();

        let started = Instant::now();
        let along_network = compute_isochrones(
            &hrdf,
            &no_exclusion,
            &walk,
            bern_args(time_limit),
            IsochroneDisplayMode::Circles, // replaced by contour lines along the network
            0,
        );
        let network_time = started.elapsed();

        let straight_areas = straight.compute_areas();
        let network_areas = along_network.compute_areas();
        log::info!(
            "{} min: straight line {straight_time:.2?}, along the network {network_time:.2?}",
            time_limit.num_minutes()
        );
        for (band, (s, n)) in straight_areas.iter().zip(&network_areas).enumerate() {
            log::info!(
                "  band {}: straight line {:.2} km², along the network {:.2} km² ({:.0}%)",
                band,
                s / 1e6,
                n / 1e6,
                100.0 * n / s
            );
            assert!(*n > 0.0, "band {band} is empty along the network");
            // The starting stops may differ slightly between the two models, and the grid is
            // aligned differently, so allow a small margin.
            assert!(
                *n <= s * 1.05,
                "band {band}: {n} m² along the network > {s} m² in a straight line"
            );
        }
    }
}

#[test_log::test(tokio::test)]
#[ignore = "requires downloading external HRDF data and the OSM extract of Switzerland"]
async fn every_stop_within_a_short_walk_is_a_starting_stop_in_both_walk_models() {
    let hrdf = hrdf().await;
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
