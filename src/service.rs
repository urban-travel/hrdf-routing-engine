use std::{
    net::{Ipv4Addr, SocketAddr},
    str::FromStr,
    sync::Arc,
};

use axum::{Json, Router, extract::Query, http::StatusCode, routing::get};
use chrono::{Duration, NaiveDate, NaiveDateTime, NaiveTime};
use geo::MultiPolygon;
use hrdf_parser::{Hrdf, timetable_end_date, timetable_start_date};
use serde::{Deserialize, Serialize};
use tower_http::cors::{Any, CorsLayer};

use crate::{
    DEFAULT_MAX_START_WALK_MINUTES, IsochroneArgs, ReverseIsochroneArgs, WalkModel,
    isochrone::{self, IsochroneDisplayMode, IsochroneMap},
};

pub async fn run_service(
    hrdf: Arc<Hrdf>,
    num_threads: usize,
    excluded_polygons: MultiPolygon,
    walk: WalkModel,
    ip_addr: Ipv4Addr,
    port: u16,
) {
    log::info!("Starting the server...");

    let hrdf_1 = Arc::clone(&hrdf);
    let hrdf_2 = Arc::clone(&hrdf);
    let hrdf_3 = Arc::clone(&hrdf);
    let cors = CorsLayer::new().allow_methods(Any).allow_origin(Any);
    let excluded_polygons = Arc::new(excluded_polygons);
    let excluded_polygons_2 = Arc::clone(&excluded_polygons);
    let walk = Arc::new(walk);
    let walk_2 = Arc::clone(&walk);

    #[rustfmt::skip]
    let app = Router::new()
        .route(
            "/metadata",
            get(move || metadata(Arc::clone(&hrdf_1))),
        )
        .route(
            "/isochrones",
            get(move |params| compute_isochrones(Arc::clone(&hrdf_2), num_threads, Arc::clone(&excluded_polygons), Arc::clone(&walk), params)),
        )
        .route(
            "/reverse-isochrones",
            get(move |params| compute_reverse_isochrones(Arc::clone(&hrdf_3), num_threads, Arc::clone(&excluded_polygons_2), Arc::clone(&walk_2), params)),
        )
        .layer(cors);
    let address = SocketAddr::from((ip_addr, port));
    let listener = tokio::net::TcpListener::bind(address).await.unwrap();

    log::info!("Listening on {ip_addr}:{port}...");

    axum::serve(listener, app).await.unwrap();
}

#[derive(Debug, Serialize)]
struct MetadataResponse {
    start_date: NaiveDate,
    end_date: NaiveDate,
}

async fn metadata(hrdf: Arc<Hrdf>) -> Json<MetadataResponse> {
    Json(MetadataResponse {
        start_date: timetable_start_date(hrdf.data_storage().timetable_metadata()).unwrap(),
        end_date: timetable_end_date(hrdf.data_storage().timetable_metadata()).unwrap(),
    })
}

/// The walk model asked for by a request: `straight`, `network` (only if the server was started
/// with a walking network) or, when absent, the server's own.
fn requested_walk_model(
    server_walk: &WalkModel,
    requested: Option<&str>,
) -> Result<WalkModel, StatusCode> {
    match requested {
        None => Ok(server_walk.clone()),
        Some("straight") => Ok(WalkModel::StraightLine),
        Some("network") if server_walk.is_network() => Ok(server_walk.clone()),
        _ => Err(StatusCode::BAD_REQUEST),
    }
}

#[derive(Debug, Deserialize)]
struct ComputeIsochronesRequest {
    origin_point_latitude: f64,
    origin_point_longitude: f64,
    departure_date: NaiveDate,
    departure_time: NaiveTime,
    time_limit: u32,
    isochrone_interval: u32,
    display_mode: String,
    find_optimal: bool,
    /// `network` or `straight`; defaults to the walk model the server was started with.
    walk_model: Option<String>,
}

async fn compute_isochrones(
    hrdf: Arc<Hrdf>,
    num_threads: usize,
    excluded_polygons: Arc<MultiPolygon>,
    server_walk: Arc<WalkModel>,
    Query(params): Query<ComputeIsochronesRequest>,
) -> Result<Json<IsochroneMap>, StatusCode> {
    // The coordinates are not checked but should be.

    let max_num_explorable_connections = 10;
    let num_starting_points = 5;
    let max_start_walk = Duration::minutes(DEFAULT_MAX_START_WALK_MINUTES);
    let start_date = timetable_start_date(hrdf.data_storage().timetable_metadata()).unwrap();
    let end_date = timetable_end_date(hrdf.data_storage().timetable_metadata()).unwrap();

    if params.departure_date < start_date || params.departure_date > end_date {
        // The departure date is outside the possible dates for the timetable.
        return Err(StatusCode::BAD_REQUEST);
    }

    if params.isochrone_interval == 0 {
        return Err(StatusCode::BAD_REQUEST);
    }

    if params.time_limit % params.isochrone_interval != 0 {
        // The result of dividing time_limit with isochrone_interval must be an integer.
        return Err(StatusCode::BAD_REQUEST);
    }

    if !["circles", "contour_line"].contains(&params.display_mode.as_str()) {
        // The display mode is incorrect.
        return Err(StatusCode::BAD_REQUEST);
    }
    let walk = requested_walk_model(&server_walk, params.walk_model.as_deref())?;
    let isochrone_args = IsochroneArgs {
        latitude: params.origin_point_latitude,
        longitude: params.origin_point_longitude,
        departure_at: NaiveDateTime::new(params.departure_date, params.departure_time),
        time_limit: Duration::minutes(params.time_limit.into()),
        interval: Duration::minutes(params.isochrone_interval.into()),
        max_num_explorable_connections,
        num_starting_points,
        max_start_walk,
        verbose: false,
    };
    let result = if params.find_optimal {
        log::info!("Computing Optimal Isochrones for {isochrone_args}");
        let res = isochrone::compute_optimal_isochrones(
            &hrdf,
            &excluded_polygons,
            &walk,
            isochrone_args,
            Duration::minutes(30),
            IsochroneDisplayMode::from_str(&params.display_mode).unwrap(),
            num_threads,
        );
        log::info!("Optimal Computation Successful");
        res
    } else {
        log::info!("Computing Isochrones for {isochrone_args}");
        let res = isochrone::compute_isochrones(
            &hrdf,
            &excluded_polygons,
            &walk,
            isochrone_args,
            IsochroneDisplayMode::from_str(&params.display_mode).unwrap(),
            num_threads,
        );
        log::info!("Normal Computation Successful");
        res
    };
    Ok(Json(result))
}

#[derive(Debug, Deserialize)]
struct ComputeReverseIsochronesRequest {
    destination_latitude: f64,
    destination_longitude: f64,
    arrival_date: NaiveDate,
    arrival_time: NaiveTime,
    time_limit: u32,
    isochrone_interval: u32,
    display_mode: String,
    find_optimal: bool,
    /// `network` or `straight`; defaults to the walk model the server was started with.
    walk_model: Option<String>,
}

async fn compute_reverse_isochrones(
    hrdf: Arc<Hrdf>,
    num_threads: usize,
    excluded_polygons: Arc<MultiPolygon>,
    server_walk: Arc<WalkModel>,
    Query(params): Query<ComputeReverseIsochronesRequest>,
) -> Result<Json<IsochroneMap>, StatusCode> {
    let max_num_explorable_connections = 10;
    let num_starting_points = 5;
    let max_start_walk = Duration::minutes(DEFAULT_MAX_START_WALK_MINUTES);
    let start_date = timetable_start_date(hrdf.data_storage().timetable_metadata()).unwrap();
    let end_date = timetable_end_date(hrdf.data_storage().timetable_metadata()).unwrap();

    if params.arrival_date < start_date || params.arrival_date > end_date {
        return Err(StatusCode::BAD_REQUEST);
    }

    if params.isochrone_interval == 0 {
        return Err(StatusCode::BAD_REQUEST);
    }

    if params.time_limit % params.isochrone_interval != 0 {
        return Err(StatusCode::BAD_REQUEST);
    }

    if !["circles", "contour_line"].contains(&params.display_mode.as_str()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let walk = requested_walk_model(&server_walk, params.walk_model.as_deref())?;

    let isochrone_args = ReverseIsochroneArgs {
        latitude: params.destination_latitude,
        longitude: params.destination_longitude,
        arrival_at: NaiveDateTime::new(params.arrival_date, params.arrival_time),
        time_limit: Duration::minutes(params.time_limit.into()),
        interval: Duration::minutes(params.isochrone_interval.into()),
        max_num_explorable_connections,
        num_starting_points,
        max_start_walk,
        verbose: false,
    };

    let result = if params.find_optimal {
        log::info!("Computing Optimal Reverse Isochrones for {isochrone_args}");
        let res = isochrone::compute_optimal_isochrones_reverse(
            &hrdf,
            &excluded_polygons,
            &walk,
            isochrone_args,
            Duration::minutes(30),
            IsochroneDisplayMode::from_str(&params.display_mode).unwrap(),
            num_threads,
        );
        log::info!("Optimal Reverse Computation Successful");
        res
    } else {
        log::info!("Computing Reverse Isochrones for {isochrone_args}");
        let res = isochrone::compute_isochrones_reverse(
            &hrdf,
            &excluded_polygons,
            &walk,
            isochrone_args,
            IsochroneDisplayMode::from_str(&params.display_mode).unwrap(),
            num_threads,
        );
        log::info!("Reverse Computation Successful");
        res
    };
    Ok(Json(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_get_the_walk_model_they_ask_for_if_the_server_has_it() {
        let straight = WalkModel::StraightLine;
        assert!(!requested_walk_model(&straight, None).unwrap().is_network());
        assert!(
            !requested_walk_model(&straight, Some("straight"))
                .unwrap()
                .is_network()
        );
        // The server was started without a walking network.
        assert_eq!(
            requested_walk_model(&straight, Some("network")).unwrap_err(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            requested_walk_model(&straight, Some("bicycle")).unwrap_err(),
            StatusCode::BAD_REQUEST
        );
    }
}
