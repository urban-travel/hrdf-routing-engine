mod connections;
mod core;
mod display;
mod exploration;
mod models;
mod route_impl;
mod utils;

use crate::isochrone::utils::wgs84_to_lv95;
use crate::routing::models::Transport;
use crate::walk::WalkModel;
use hrdf_parser::Hrdf;
use hrdf_parser::Model;
use hrdf_parser::{CoordinateSystem, Coordinates};
pub use models::RouteResult as Route;
pub use models::RouteSectionResult as RouteSection;
use orx_parallel::*;

use connections::DepartureCache;
use core::{compute_routing, compute_routing_reverse, compute_routing_with_cache};

use chrono::{Duration, NaiveDateTime};
use models::RoutingAlgorithmArgs;

/// Finds the fastest route from the departure stop to the arrival stop.
/// It may not be the one which takes the less time since there is no departure
/// time optimization. The only guaratnee is that it si the route that arrives the earliest.
/// The departure date and time must be within the timetable period.
pub fn plan_journey(
    hrdf: &Hrdf,
    departure_stop_id: i32,
    arrival_stop_id: i32,
    departure_at: NaiveDateTime,
    max_num_explorable_connections: i32,
    verbose: bool,
) -> Option<Route> {
    let result = compute_routing(
        hrdf.data_storage(),
        departure_stop_id,
        departure_at,
        max_num_explorable_connections,
        verbose,
        RoutingAlgorithmArgs::solve_from_departure_stop_to_arrival_stop(arrival_stop_id),
    )
    .remove(&arrival_stop_id);

    if verbose && let Some(rou) = &result {
        println!();
        rou.print(hrdf.data_storage());
    }

    result
}

/// Finds the latest possible departure from the departure stop to arrive at the arrival stop by arrival_at.
pub fn plan_journey_reverse(
    hrdf: &Hrdf,
    departure_stop_id: i32,
    arrival_stop_id: i32,
    arrival_at: NaiveDateTime,
    max_num_explorable_connections: i32,
    verbose: bool,
) -> Option<Route> {
    let result = compute_routing_reverse(
        hrdf.data_storage(),
        arrival_stop_id,
        arrival_at,
        max_num_explorable_connections,
        verbose,
        RoutingAlgorithmArgs::solve_from_departure_stop_to_arrival_stop(departure_stop_id),
    )
    .remove(&departure_stop_id);

    if verbose && let Some(rou) = &result {
        println!();
        rou.print(hrdf.data_storage());
    }

    result
}

/// Finds the route that takes the least time while arriving the earliest possioble.
/// It basically moves from the departure stop to the arrival stop.
/// The departure date and time must be within the timetable period.
pub fn plan_shortest_journey_with_reverse(
    hrdf: &Hrdf,
    departure_stop_id: i32,
    arrival_stop_id: i32,
    departure_at: NaiveDateTime,
    max_num_explorable_connections: i32,
    verbose: bool,
) -> Option<Route> {
    let route = plan_journey(
        hrdf,
        departure_stop_id,
        arrival_stop_id,
        departure_at,
        max_num_explorable_connections,
        false,
    )?;
    let arrival_at = route.arrival_at();
    println!("=======================================================");
    println!(
        "Dep: {departure_at:?}, Arr: {arrival_at:?}, dep_id: {departure_stop_id}, arr_id: {arrival_stop_id}"
    );

    let route = plan_journey_reverse(
        hrdf,
        departure_stop_id,
        arrival_stop_id,
        arrival_at,
        max_num_explorable_connections,
        false,
    )?;
    let departure_at = route.departure_at();
    let arrival_at = route.arrival_at();
    println!(
        "Dep: {departure_at:?}, Arr: {arrival_at:?}, dep_id: {departure_stop_id}, arr_id: {arrival_stop_id}"
    );
    if verbose {
        println!();
        route.print(hrdf.data_storage());
    }
    Some(route)
}

/// Finds the route that takes the least time while arriving the earliest possioble.
/// It basically moves from the departure stop to the arrival stop.
/// The departure date and time must be within the timetable period.
pub fn plan_shortest_journey(
    hrdf: &Hrdf,
    departure_stop_id: i32,
    arrival_stop_id: i32,
    departure_at: NaiveDateTime,
    max_num_explorable_connections: i32,
    verbose: bool,
) -> Option<Route> {
    let mut route = plan_journey(
        hrdf,
        departure_stop_id,
        arrival_stop_id,
        departure_at,
        max_num_explorable_connections,
        false,
    )?;
    let mut dep_time = route.departure_at();
    let arrival_at = route.arrival_at();
    dep_time += Duration::minutes(1);
    let route = loop {
        let current_route = plan_journey(
            hrdf,
            departure_stop_id,
            arrival_stop_id,
            dep_time,
            max_num_explorable_connections,
            false,
        );

        if let Some(cr) = current_route {
            if arrival_at < cr.arrival_at() || dep_time >= cr.departure_at() + Duration::minutes(1)
            {
                break route;
            }
            dep_time = cr.departure_at() + Duration::minutes(1);
            route = cr;
        } else {
            break route;
        }
    };
    if verbose {
        println!();
        route.print(hrdf.data_storage());
    }
    Some(route)
}

/// Finds all stops that can be reached within a time limit from the departured stop.
/// The departure date and time must be within the timetable period.
#[allow(dead_code)]
pub fn find_reachable_stops_within_time_limit(
    hrdf: &Hrdf,
    departure_stop_id: i32,
    departure_at: NaiveDateTime,
    time_limit: Duration,
    max_num_explorable_connections: i32,
    verbose: bool,
) -> Vec<Route> {
    let routes = compute_routing(
        hrdf.data_storage(),
        departure_stop_id,
        departure_at,
        max_num_explorable_connections,
        verbose,
        RoutingAlgorithmArgs::solve_from_departure_stop_to_reachable_arrival_stops(
            departure_at.checked_add_signed(time_limit).unwrap(),
        ),
    );
    routes.into_values().collect()
}

/// Given a starting point (long/lat) find the Routes given a time limit.
/// We first find num_starting_points stops that are reachable by foot
#[allow(clippy::too_many_arguments)]
pub fn compute_routes_from_origin(
    hrdf: &Hrdf,
    walk: &WalkModel,
    origin_point_latitude: f64,
    origin_point_longitude: f64,
    departure_at: NaiveDateTime,
    time_limit: Duration,
    num_starting_points: usize,
    num_threads: usize,
    max_num_explorable_connections: i32,
    verbose: bool,
) -> Vec<Route> {
    // Create a list of stops close enough to be of interest
    // We limit ourselves to the 10 closest. It may not be the best choice but otherwise the
    // computation becomes very slow due to the combinatory nature of the problem
    let departure_stops = walk.starting_stops(
        hrdf.data_storage(),
        origin_point_latitude,
        origin_point_longitude,
        time_limit,
        num_starting_points,
    );

    let departure_cache = DepartureCache::default();
    let mut routes = departure_stops
        .par()
        .num_threads(num_threads)
        .flat_map(|(departure_stop, walk_duration)| {
            // The departure time is calculated according to the time it takes to walk to the departure stop.
            let adjusted_departure_at = departure_at.checked_add_signed(*walk_duration).unwrap();
            let adjusted_time_limit = time_limit - *walk_duration;
            if verbose {
                log::info!(
                    "Departure stop : {:?}, Adjusted departure at : {:?}, Adjusted time limit : {:?}",
                    departure_stop,
                    adjusted_departure_at,
                    adjusted_time_limit
                );
            }

            let local_routes: Vec<_> = compute_routing_with_cache(
                hrdf.data_storage(),
                departure_stop.id(),
                adjusted_departure_at,
                max_num_explorable_connections,
                verbose,
                RoutingAlgorithmArgs::solve_from_departure_stop_to_reachable_arrival_stops(
                    adjusted_departure_at.checked_add_signed(adjusted_time_limit).unwrap(),
                )
                .with_end_footpaths(walk.uses_end_footpaths()),
                &departure_cache,
            ).into_values().collect();

            local_routes
        })
        .collect::<Vec<_>>();

    // A false route is created to represent the point of origin in the results.
    let (easting, northing) = wgs84_to_lv95(origin_point_latitude, origin_point_longitude);
    let route = Route::new(
        NaiveDateTime::default(),
        departure_at,
        vec![RouteSection::new(
            None,
            0,
            Some(Coordinates::default()),
            Some(Coordinates::default()),
            0,
            Some(Coordinates::new(CoordinateSystem::LV95, easting, northing)),
            Some(Coordinates::default()),
            Some(NaiveDateTime::default()),
            Some(NaiveDateTime::default()),
            Some(0),
            Transport::Unknown,
        )],
    );
    routes.push(route);
    routes
}

/// Finds all origin stops from which the arrival stop can be reached within a time limit.
/// The arrival date and time must be within the timetable period.
#[allow(dead_code)]
pub fn find_origin_stops_within_time_limit(
    hrdf: &Hrdf,
    arrival_stop_id: i32,
    arrival_at: NaiveDateTime,
    time_limit: Duration,
    max_num_explorable_connections: i32,
    verbose: bool,
) -> Vec<Route> {
    let routes = compute_routing_reverse(
        hrdf.data_storage(),
        arrival_stop_id,
        arrival_at,
        max_num_explorable_connections,
        verbose,
        RoutingAlgorithmArgs::solve_from_arrival_stop_to_reachable_departure_stops(
            arrival_at.checked_sub_signed(time_limit).unwrap(),
        ),
    );
    routes.into_values().collect()
}

/// Given a destination point (lat/lon) and arrival time, find all origin stops
/// from which the destination can be reached within the time limit.
#[allow(clippy::too_many_arguments)]
pub fn compute_routes_to_destination(
    hrdf: &Hrdf,
    walk: &WalkModel,
    destination_latitude: f64,
    destination_longitude: f64,
    arrival_at: NaiveDateTime,
    time_limit: Duration,
    num_starting_points: usize,
    num_threads: usize,
    max_num_explorable_connections: i32,
    verbose: bool,
) -> Vec<Route> {
    let arrival_stops = walk.starting_stops(
        hrdf.data_storage(),
        destination_latitude,
        destination_longitude,
        time_limit,
        num_starting_points,
    );

    let mut routes = arrival_stops
        .par()
        .num_threads(num_threads)
        .flat_map(|(arrival_stop, walk_duration)| {
            // The person walks from the arrival stop to the destination, so they must arrive at
            // the stop earlier to have time to walk.
            let adjusted_arrival_at = arrival_at.checked_sub_signed(*walk_duration).unwrap();
            let adjusted_time_limit = time_limit - *walk_duration;
            if verbose {
                log::info!(
                    "Arrival stop : {:?}, Adjusted arrival at : {:?}, Adjusted time limit : {:?}",
                    arrival_stop,
                    adjusted_arrival_at,
                    adjusted_time_limit
                );
            }

            compute_routing_reverse(
                hrdf.data_storage(),
                arrival_stop.id(),
                adjusted_arrival_at,
                max_num_explorable_connections,
                verbose,
                RoutingAlgorithmArgs::solve_from_arrival_stop_to_reachable_departure_stops(
                    adjusted_arrival_at
                        .checked_sub_signed(adjusted_time_limit)
                        .unwrap(),
                )
                .with_end_footpaths(walk.uses_end_footpaths()),
            )
            .into_values()
            .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();

    // A synthetic route representing the destination point itself.
    let (easting, northing) = wgs84_to_lv95(destination_latitude, destination_longitude);
    let route = Route::new(
        arrival_at,
        NaiveDateTime::default(),
        vec![RouteSection::new(
            None,
            0,
            Some(Coordinates::new(CoordinateSystem::LV95, easting, northing)),
            Some(Coordinates::default()),
            0,
            Some(Coordinates::default()),
            Some(Coordinates::default()),
            Some(NaiveDateTime::default()),
            Some(NaiveDateTime::default()),
            Some(0),
            Transport::Unknown,
        )],
    );
    routes.push(route);
    routes
}

#[cfg(test)]
mod end_footpath_tests {
    use chrono::Duration;
    use hrdf_parser::Hrdf;

    use super::{Route, RoutingAlgorithmArgs, compute_routing, compute_routing_reverse};
    use crate::utils::create_date_time;

    /// Number of routes whose first or last leg is a footpath.
    fn count_footpath_ends(routes: &[Route]) -> (usize, usize) {
        let starts = routes
            .iter()
            .filter(|r| r.sections().first().is_some_and(|s| s.is_walking_trip()))
            .count();
        let ends = routes
            .iter()
            .filter(|r| r.sections().last().is_some_and(|s| s.is_walking_trip()))
            .count();
        (starts, ends)
    }

    #[test_log::test(tokio::test)]
    #[ignore = "requires downloading external HRDF data"]
    async fn footpaths_are_only_used_between_vehicles_when_end_footpaths_are_disabled() {
        let hrdf = Hrdf::try_from_year(2025, false, None).await.unwrap();
        let data_storage = hrdf.data_storage();
        let at = create_date_time(2025, 6, 17, 8, 0);
        let limit = Duration::minutes(45);

        // Bern and Zürich HB both have HRDF footpaths to nearby stops.
        for stop_id in [8507000, 8503000] {
            let forward = |end_footpaths| -> Vec<Route> {
                compute_routing(
                    data_storage,
                    stop_id,
                    at,
                    10,
                    false,
                    RoutingAlgorithmArgs::solve_from_departure_stop_to_reachable_arrival_stops(
                        at + limit,
                    )
                    .with_end_footpaths(end_footpaths),
                )
                .into_values()
                .collect()
            };
            let reverse = |end_footpaths| -> Vec<Route> {
                compute_routing_reverse(
                    data_storage,
                    stop_id,
                    at,
                    10,
                    false,
                    RoutingAlgorithmArgs::solve_from_arrival_stop_to_reachable_departure_stops(
                        at - limit,
                    )
                    .with_end_footpaths(end_footpaths),
                )
                .into_values()
                .collect()
            };

            // With footpaths allowed at the ends (the default), some journeys use them: forward
            // ones start or end with a footpath, reverse ones too.
            let (starts, ends) = count_footpath_ends(&forward(true));
            assert!(starts > 0 && ends > 0, "{stop_id} forward: {starts} {ends}");
            let (starts, ends) = count_footpath_ends(&reverse(true));
            assert!(starts > 0 && ends > 0, "{stop_id} reverse: {starts} {ends}");

            // Without, no journey starts or ends with a footpath, but footpaths between two
            // vehicles are still used.
            for (direction, routes) in [("forward", forward(false)), ("reverse", reverse(false))] {
                assert!(!routes.is_empty(), "{stop_id} {direction}: no routes");
                assert_eq!(
                    count_footpath_ends(&routes),
                    (0, 0),
                    "{stop_id} {direction}: footpath at a journey end"
                );
                let transfers_on_foot = routes
                    .iter()
                    .filter(|r| r.sections().iter().any(|s| s.is_walking_trip()))
                    .count();
                assert!(
                    transfers_on_foot > 0,
                    "{stop_id} {direction}: no footpath between vehicles"
                );
            }
        }
    }
}
