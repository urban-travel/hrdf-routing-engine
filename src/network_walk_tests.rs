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
        Duration::minutes(DEFAULT_MAX_START_WALK_MINUTES),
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
async fn network_routes_neither_start_nor_end_with_a_footpath() {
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
        0,
        args.max_num_explorable_connections,
        false,
    );
    // The synthetic route of the origin point itself is a single walking section.
    let journeys: Vec<_> = routes
        .iter()
        .filter(|r| r.sections().iter().any(|s| !s.is_walking_trip()))
        .collect();
    assert!(!journeys.is_empty());
    for route in journeys {
        assert!(!route.sections().first().unwrap().is_walking_trip());
        assert!(!route.sections().last().unwrap().is_walking_trip());
    }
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
async fn every_stop_within_a_short_walk_is_a_starting_stop_along_the_network() {
    let hrdf = hrdf().await;
    let walk = network_walk().await;
    let num_starting_points = 5;

    // Bern station (8507000) is 100 m from the origin, but along the network five bus and tram
    // stops are closer to walk to.
    let stops = walk.starting_stops(
        hrdf.data_storage(),
        BERN.0,
        BERN.1,
        Duration::minutes(30),
        num_starting_points,
    );
    let ids: Vec<i32> = stops.iter().map(|(stop, _)| stop.id()).collect();
    log::info!("{} starting stops: {ids:?}", ids.len());
    assert!(
        ids.contains(&8507000),
        "Bern station is not a starting stop"
    );
    assert!(ids.len() > num_starting_points);
    let max_start_walk = Duration::minutes(DEFAULT_MAX_START_WALK_MINUTES);
    assert!(
        stops
            .iter()
            .skip(num_starting_points)
            .all(|(_, walk)| *walk <= max_start_walk)
    );

    // In a straight line, exactly the closest ones are used, as before.
    let straight = WalkModel::StraightLine.starting_stops(
        hrdf.data_storage(),
        BERN.0,
        BERN.1,
        Duration::minutes(30),
        num_starting_points,
    );
    assert_eq!(straight.len(), num_starting_points);
}

/// A memory figure of this process (`VmRSS` or `VmHWM`), in GB.
fn memory_gb(field: &str) -> f64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with(field)).unwrap();
    let kb: f64 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    kb / 1024.0 / 1024.0
}

/// The network reaching the stops beyond Switzerland within `reach` of the timetable's rides, as
/// the CLI and the server build it (built and cached on first use).
async fn network_beyond_switzerland(reach: Duration) -> Arc<WalkNetwork> {
    let hrdf = hrdf().await;
    Arc::new(
        WalkNetwork::try_new_reaching(SWITZERLAND_PBF_URL, hrdf.data_storage(), reach, false, None)
            .await
            .unwrap(),
    )
}

#[test_log::test(tokio::test)]
#[ignore = "requires downloading external HRDF data, the OSM extract of Switzerland and those of the regions the timetable reaches"]
async fn long_isochrones_walk_along_the_network_where_it_has_data_and_in_straight_lines_beyond() {
    use geo::{Contains, Point};

    let hrdf = hrdf().await;
    let no_exclusion = MultiPolygon::new(vec![]);
    let walk_along = |network: Arc<WalkNetwork>| {
        WalkModel::Network(NetworkWalk::new(
            network,
            DEFAULT_MAX_OFFROAD_DISTANCE_M,
            Duration::minutes(DEFAULT_MAX_START_WALK_MINUTES),
        ))
    };
    let models = [
        ("straight line", WalkModel::StraightLine),
        ("Swiss network", walk_along(network().await)),
        (
            "network reaching 60 min",
            walk_along(network_beyond_switzerland(Duration::minutes(60)).await),
        ),
    ];
    let time_limit = Duration::minutes(120);

    // Origins next to the border, and a town across it that a train reaches well within the limit.
    for (origin, (latitude, longitude), (town, town_latitude, town_longitude)) in [
        ("Basel", (47.5476, 7.5896), ("Mulhouse", 47.7468, 7.3389)),
        ("Geneva", (46.2102, 6.1426), ("Annemasse", 46.1934, 6.2349)),
    ] {
        let args = IsochroneArgs {
            latitude,
            longitude,
            departure_at: create_date_time(2025, 6, 17, 8, 0),
            time_limit,
            interval: Duration::minutes(30),
            max_num_explorable_connections: 10,
            num_starting_points: 5,
            verbose: false,
        };
        let mut straight_areas = Vec::new();
        for (name, walk) in &models {
            let started = Instant::now();
            let map = compute_isochrones(
                &hrdf,
                &no_exclusion,
                walk,
                args.clone(),
                IsochroneDisplayMode::ContourLine,
                0,
            );
            let elapsed = started.elapsed();
            let areas = map.compute_areas();
            log::info!(
                "{origin}, {name} ({elapsed:.2?}): {}",
                areas
                    .iter()
                    .enumerate()
                    .map(|(band, a)| format!("{} min {:.0} km²", 30 * (band + 1), a / 1e6))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            if let Ok(dir) = std::env::var("ISOCHRONE_SVG_DIR") {
                let path = format!("{dir}/{origin}_{}.svg", name.replace(' ', "_"));
                map.write_svg(&path, 1.0 / 100.0, None).unwrap();
            }

            let last_band = map.band_polygons().pop().unwrap();
            assert!(
                last_band.contains(&Point::new(town_latitude, town_longitude)),
                "{origin}, {name}: {town} is not reached within {time_limit}"
            );
            if straight_areas.is_empty() {
                straight_areas = areas;
            } else {
                for (band, (s, a)) in straight_areas.iter().zip(&areas).enumerate() {
                    assert!(
                        *a > 0.0 && *a <= s * 1.05,
                        "{origin}, {name}, band {band}: {a} m² vs {s} m² in a straight line"
                    );
                }
            }
        }
    }
}

/// Median of the durations of `runs` calls of `f`, and the last result.
fn median_time<T>(runs: usize, mut f: impl FnMut() -> T) -> (std::time::Duration, T) {
    let mut times = Vec::new();
    let mut result = None;
    for _ in 0..runs {
        let started = Instant::now();
        result = Some(f());
        times.push(started.elapsed());
    }
    times.sort();
    (times[runs / 2], result.unwrap())
}

#[test_log::test(tokio::test)]
#[ignore = "requires downloading external HRDF data, the OSM extract of Switzerland and those of the regions the timetable reaches"]
async fn measures_the_overhead_of_walking_along_the_network() {
    use crate::isochrone::{contour_line::get_polygons, unique_coordinates_from_routes};

    let hrdf = hrdf().await;
    let no_exclusion = MultiPolygon::new(vec![]);
    let walk_along = |network: Arc<WalkNetwork>| {
        WalkModel::Network(NetworkWalk::new(
            network,
            DEFAULT_MAX_OFFROAD_DISTANCE_M,
            Duration::minutes(DEFAULT_MAX_START_WALK_MINUTES),
        ))
    };

    // Loading the networks, in a process that already holds the timetable.
    let rss = memory_gb("VmRSS");
    let started = Instant::now();
    let swiss = Arc::new(
        WalkNetwork::try_new(SWITZERLAND_PBF_URL, false, None)
            .await
            .unwrap(),
    );
    log::info!(
        "LOAD Swiss network: {:.1?}, +{:.2} GB RAM",
        started.elapsed(),
        memory_gb("VmRSS") - rss
    );
    let rss = memory_gb("VmRSS");
    let started = Instant::now();
    let extended = network_beyond_switzerland(Duration::minutes(60)).await;
    log::info!(
        "LOAD network reaching 60 min: {:.1?}, +{:.2} GB RAM",
        started.elapsed(),
        memory_gb("VmRSS") - rss
    );

    let models = [
        ("straight", WalkModel::StraightLine),
        ("swiss", walk_along(swiss)),
        ("reach60", walk_along(extended)),
    ];
    let departure_at = create_date_time(2025, 6, 17, 8, 0);
    let runs = 3;

    for (origin, (latitude, longitude)) in [
        ("Bern", BERN),
        ("Zurich", (47.3779, 8.5403)),
        ("Basel", (47.5476, 7.5896)),
        ("Geneva", (46.2102, 6.1426)),
        ("Lugano", (46.0055, 8.9468)),
    ] {
        for minutes in [30, 60, 120] {
            let time_limit = Duration::minutes(minutes);
            let args = IsochroneArgs {
                latitude,
                longitude,
                departure_at,
                time_limit,
                interval: Duration::minutes(minutes / 3),
                max_num_explorable_connections: 10,
                num_starting_points: 5,
                verbose: false,
            };
            for (name, walk) in &models {
                // The stages of `compute_isochrones`, timed one by one.
                let (routing, routes) = median_time(runs, || {
                    compute_routes_from_origin(
                        &hrdf,
                        walk,
                        latitude,
                        longitude,
                        departure_at,
                        time_limit,
                        5,
                        0,
                        10,
                        false,
                    )
                });
                let reached = unique_coordinates_from_routes(&routes, departure_at);
                let (walking, area) =
                    median_time(runs, || walk.area_points(reached.clone(), time_limit));
                let bounding_box = walk.align_bounding_box(area.bounding_box(time_limit));
                let (grid_time, (grid, nx, ny, dx)) =
                    median_time(runs, || area.grid(bounding_box, time_limit, 100.0, 0));
                let (polygons, _) = median_time(runs, || {
                    (1..=3)
                        .map(|i| get_polygons(&grid, nx, ny, bounding_box.0, args.interval * i, dx))
                        .collect::<Vec<_>>()
                });
                let (total, _) = median_time(runs, || {
                    compute_isochrones(
                        &hrdf,
                        &no_exclusion,
                        walk,
                        args.clone(),
                        IsochroneDisplayMode::ContourLine,
                        0,
                    )
                });
                log::info!(
                    "ROW {origin} {minutes} {name} total {} routing {} walking {} grid {} polygons {} cells {} points {}",
                    total.as_millis(),
                    routing.as_millis(),
                    walking.as_millis(),
                    grid_time.as_millis(),
                    polygons.as_millis(),
                    nx * ny,
                    area.points().len(),
                );
            }
        }
    }

    // Optimal isochrones (61 departure times), as used for the hectare surfaces.
    for (name, walk) in &models {
        let started = Instant::now();
        crate::isochrone::compute_optimal_isochrones(
            &hrdf,
            &no_exclusion,
            walk,
            bern_args(Duration::minutes(60)),
            Duration::minutes(30),
            IsochroneDisplayMode::ContourLine,
            0,
        );
        log::info!(
            "OPTIMAL Bern 60 min ±30 min {name}: {:.1?}",
            started.elapsed()
        );
    }
}
