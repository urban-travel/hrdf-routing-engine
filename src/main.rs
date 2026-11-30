use futures::future::join_all;
use hrdf_routing_engine::{Cli, Mode, WalkNetworkArgs};
use std::error::Error;
#[cfg(feature = "hectare")]
use std::fs::File;
#[cfg(feature = "hectare")]
use std::io::Write;
use std::sync::Arc;

use chrono::Duration;
use clap::Parser;
use hrdf_parser::Hrdf;
use hrdf_routing_engine::{
    ExcludedPolygons, LAKES_GEOJSON_URLS, WalkModel, plan_journey, plan_journey_reverse,
    run_average, run_average_reverse, run_comparison, run_debug, run_optimal, run_optimal_reverse,
    run_service, run_simple, run_simple_reverse, run_worst,
};
#[cfg(feature = "hectare")]
use hrdf_routing_engine::{
    HectareData, load_hectare_jobs, run_surface_per_ha, run_surface_per_ha_reverse,
};
use log::LevelFilter;

/// Walk along the OpenStreetMap network if `--walk-network` is given, in a straight line otherwise.
/// The network reaches the stops abroad within `--walk-network-reach` of the timetable's rides.
#[cfg(feature = "walk-network")]
async fn walk_model(
    args: &WalkNetworkArgs,
    force_rebuild: bool,
    cache_prefix: &Option<String>,
    hrdf: &Hrdf,
) -> Result<WalkModel, Box<dyn Error>> {
    use hrdf_routing_engine::{NetworkWalk, WalkNetwork};

    let Some(source) = &args.walk_network else {
        return Ok(WalkModel::StraightLine);
    };
    let network = if args.walk_network_reach > 0 {
        WalkNetwork::try_new_reaching(
            source,
            hrdf.data_storage(),
            Duration::minutes(args.walk_network_reach),
            force_rebuild,
            cache_prefix.clone(),
        )
        .await?
    } else {
        WalkNetwork::try_new(source, force_rebuild, cache_prefix.clone()).await?
    };
    Ok(WalkModel::Network(NetworkWalk::new(
        Arc::new(network),
        args.max_offroad_distance,
    )))
}

#[cfg(not(feature = "walk-network"))]
async fn walk_model(
    _args: &WalkNetworkArgs,
    _force_rebuild: bool,
    _cache_prefix: &Option<String>,
    _hrdf: &Hrdf,
) -> Result<WalkModel, Box<dyn Error>> {
    Ok(WalkModel::StraightLine)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    simple_logger::SimpleLogger::new()
        .with_level(LevelFilter::Off)
        .with_module_level("hrdf_routing_engine", LevelFilter::Info)
        .env()
        .init()
        .unwrap();

    let cli = Cli::parse();

    let excluded_polygons = ExcludedPolygons::try_new(
        &LAKES_GEOJSON_URLS,
        cli.force_rebuild,
        cli.cache_prefix.clone(),
    )
    .await?;

    match cli.mode {
        Mode::Debug => {
            let hrdf =
                Hrdf::try_from_year(2025, cli.force_rebuild, cli.cache_prefix.clone()).await?;
            run_debug(hrdf);
        }
        Mode::Journey { journey_args } => {
            let journey_args = journey_args.finalize()?;
            let hrdf = Hrdf::try_from_date(
                journey_args.departure_at.date(),
                cli.force_rebuild,
                cli.cache_prefix.clone(),
            )
            .await?;

            let _ = plan_journey(
                &hrdf,
                journey_args.departure_stop_id,
                journey_args.arrival_stop_id,
                journey_args.departure_at,
                journey_args.max_num_explorable_connections,
                journey_args.verbose,
            )
            .unwrap_or_else(|| panic!("Error: no journey found for {journey_args}"));
        }
        Mode::ReverseJourney {
            reverse_journey_args,
        } => {
            let args = reverse_journey_args.finalize()?;
            let hrdf = Hrdf::try_from_date(
                args.arrival_at.date(),
                cli.force_rebuild,
                cli.cache_prefix.clone(),
            )
            .await?;

            let _ = plan_journey_reverse(
                &hrdf,
                args.departure_stop_id,
                args.arrival_stop_id,
                args.arrival_at,
                args.max_num_explorable_connections,
                args.verbose,
            )
            .unwrap_or_else(|| panic!("Error: no reverse journey found for {args}"));
        }
        Mode::Serve { address, ports } => {
            let hrdf_2026 =
                Hrdf::try_from_year(2026, cli.force_rebuild, cli.cache_prefix.clone()).await?;
            let walk =
                walk_model(&cli.walk, cli.force_rebuild, &cli.cache_prefix, &hrdf_2026).await?;
            let ahrdf = Arc::new(hrdf_2026);
            let services: Vec<_> = ports
                .into_iter()
                .map(|p| {
                    let value = excluded_polygons.clone();
                    let hrdf = Arc::clone(&ahrdf);
                    let walk = walk.clone();
                    async move {
                        run_service(hrdf, cli.num_threads, value, walk, address, p).await;
                    }
                })
                .collect();
            join_all(services).await;
        }
        Mode::Optimal {
            isochrone_args,
            delta_time,
            mode,
        } => {
            let isochrone_args = isochrone_args.finalize()?;
            let hrdf = Hrdf::try_from_date(
                isochrone_args.departure_at.date(),
                cli.force_rebuild,
                cli.cache_prefix.clone(),
            )
            .await?;
            let walk = walk_model(&cli.walk, cli.force_rebuild, &cli.cache_prefix, &hrdf).await?;
            run_optimal(
                hrdf,
                excluded_polygons,
                &walk,
                isochrone_args,
                Duration::minutes(delta_time),
                mode,
                cli.num_threads,
            )?;
        }
        Mode::Worst {
            isochrone_args,
            delta_time,
            mode,
        } => {
            let isochrone_args = isochrone_args.finalize()?;
            let hrdf = Hrdf::try_from_date(
                isochrone_args.departure_at.date(),
                cli.force_rebuild,
                cli.cache_prefix.clone(),
            )
            .await?;
            let walk = walk_model(&cli.walk, cli.force_rebuild, &cli.cache_prefix, &hrdf).await?;
            run_worst(
                hrdf,
                excluded_polygons,
                &walk,
                isochrone_args,
                Duration::minutes(delta_time),
                mode,
                cli.num_threads,
            )?;
        }
        Mode::Simple {
            isochrone_args,
            mode,
        } => {
            let isochrone_args = isochrone_args.finalize()?;
            let hrdf = Hrdf::try_from_date(
                isochrone_args.departure_at.date(),
                cli.force_rebuild,
                cli.cache_prefix.clone(),
            )
            .await?;
            let walk = walk_model(&cli.walk, cli.force_rebuild, &cli.cache_prefix, &hrdf).await?;
            run_simple(
                hrdf,
                excluded_polygons,
                &walk,
                isochrone_args,
                mode,
                cli.num_threads,
            )?;
        }
        Mode::Average {
            isochrone_args,
            delta_time,
        } => {
            let isochrone_args = isochrone_args.finalize()?;
            let hrdf_2026 = Hrdf::try_from_date(
                isochrone_args.departure_at.date(),
                cli.force_rebuild,
                cli.cache_prefix.clone(),
            )
            .await?;
            let walk =
                walk_model(&cli.walk, cli.force_rebuild, &cli.cache_prefix, &hrdf_2026).await?;
            run_average(
                hrdf_2026,
                excluded_polygons,
                &walk,
                isochrone_args,
                Duration::minutes(delta_time),
                cli.num_threads,
            )?;
        }
        Mode::Compare {
            isochrone_args,
            mode,
            old_departure_at,
            delta_time,
        } => {
            let args_new = isochrone_args.clone().finalize()?;
            let args_old = isochrone_args
                .set_departure_at(old_departure_at)
                .finalize()?;

            let hrdf_old = Hrdf::try_from_date(
                args_old.departure_at.date(),
                cli.force_rebuild,
                cli.cache_prefix.clone(),
            )
            .await?;
            let hrdf_new = Hrdf::try_from_date(
                args_new.departure_at.date(),
                cli.force_rebuild,
                cli.cache_prefix.clone(),
            )
            .await?;
            let walk =
                walk_model(&cli.walk, cli.force_rebuild, &cli.cache_prefix, &hrdf_new).await?;
            run_comparison(
                hrdf_old,
                hrdf_new,
                excluded_polygons,
                &walk,
                args_old,
                args_new,
                Duration::minutes(delta_time),
                mode,
                cli.num_threads,
            )?;
        }

        Mode::ReverseSimple {
            isochrone_args,
            mode,
        } => {
            let isochrone_args = isochrone_args.finalize()?;
            let hrdf = Hrdf::try_from_date(
                isochrone_args.arrival_at.date(),
                cli.force_rebuild,
                cli.cache_prefix.clone(),
            )
            .await?;
            let walk = walk_model(&cli.walk, cli.force_rebuild, &cli.cache_prefix, &hrdf).await?;
            run_simple_reverse(
                hrdf,
                excluded_polygons,
                &walk,
                isochrone_args,
                mode,
                cli.num_threads,
            )?;
        }
        Mode::ReverseOptimal {
            isochrone_args,
            delta_time,
            mode,
        } => {
            let isochrone_args = isochrone_args.finalize()?;
            let hrdf = Hrdf::try_from_date(
                isochrone_args.arrival_at.date(),
                cli.force_rebuild,
                cli.cache_prefix.clone(),
            )
            .await?;
            let walk = walk_model(&cli.walk, cli.force_rebuild, &cli.cache_prefix, &hrdf).await?;
            run_optimal_reverse(
                hrdf,
                excluded_polygons,
                &walk,
                isochrone_args,
                Duration::minutes(delta_time),
                mode,
                cli.num_threads,
            )?;
        }
        Mode::ReverseAverage {
            isochrone_args,
            delta_time,
        } => {
            let isochrone_args = isochrone_args.finalize()?;
            let hrdf = Hrdf::try_from_date(
                isochrone_args.arrival_at.date(),
                cli.force_rebuild,
                cli.cache_prefix.clone(),
            )
            .await?;
            let walk = walk_model(&cli.walk, cli.force_rebuild, &cli.cache_prefix, &hrdf).await?;
            run_average_reverse(
                hrdf,
                excluded_polygons,
                &walk,
                isochrone_args,
                Duration::minutes(delta_time),
                cli.num_threads,
            )?;
        }

        #[cfg(feature = "hectare")]
        Mode::Hectare {
            isochrone_args,
            delta_time,
            url,
        } => {
            use hrdf_routing_engine::IsochroneDisplayMode;

            let isochrone_args = isochrone_args.finalize()?;
            let hectare =
                HectareData::new(&url, cli.force_rebuild, cli.cache_prefix.clone()).await?;
            let hrdf_2026 = Hrdf::try_from_date(
                isochrone_args.departure_at.date(),
                cli.force_rebuild,
                cli.cache_prefix.clone(),
            )
            .await?;
            let walk =
                walk_model(&cli.walk, cli.force_rebuild, &cli.cache_prefix, &hrdf_2026).await?;
            let surfaces = run_surface_per_ha(
                hrdf_2026,
                excluded_polygons,
                &walk,
                hectare,
                isochrone_args.clone(),
                Duration::minutes(delta_time),
                IsochroneDisplayMode::Circles,
                cli.num_threads,
            )?;

            let data = serde_json::to_string_pretty(&surfaces).unwrap();
            let fname = format!(
                "hectare_{}_{}.json",
                isochrone_args.departure_at, isochrone_args.time_limit
            );
            let mut f = File::create(&fname).expect("Unable to create file");
            f.write_all(data.as_bytes()).expect("Unable to write data");
        }
        #[cfg(feature = "hectare")]
        Mode::HectareReverse {
            arrival_at,
            routing,
            delta_time,
            url,
        } => {
            let records =
                load_hectare_jobs(&url, cli.force_rebuild, cli.cache_prefix.clone()).await?;
            let hrdf = Hrdf::try_from_date(
                arrival_at.date(),
                cli.force_rebuild,
                cli.cache_prefix.clone(),
            )
            .await?;
            let walk = walk_model(&cli.walk, cli.force_rebuild, &cli.cache_prefix, &hrdf).await?;
            let surfaces = run_surface_per_ha_reverse(
                &hrdf,
                &excluded_polygons,
                &walk,
                records,
                arrival_at,
                &routing,
                Duration::minutes(delta_time),
                cli.num_threads,
            );
            let time_limit = Duration::minutes(routing.time_limit);
            let fname = format!("hectare_reverse_{arrival_at}_{time_limit}.json");
            let file = tempfile::NamedTempFile::new_in(".")?;
            let mut writer = std::io::BufWriter::new(file.as_file());
            serde_json::to_writer_pretty(&mut writer, &surfaces)?;
            writer.flush()?;
            drop(writer);
            file.persist(fname)?;
        }
    }

    Ok(())
}
