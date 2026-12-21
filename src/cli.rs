use std::net::Ipv4Addr;

use chrono::{Duration, NaiveDateTime};
use clap::{Args, Parser, Subcommand};

#[cfg(feature = "hectare")]
use crate::IsochroneHectareArgs;
use crate::{
    IsochroneArgs, IsochroneDisplayMode, JourneyArgs, RResult, ReverseIsochroneArgs,
    ReverseJourneyArgs,
};

#[derive(Parser, Debug, Clone)]
pub struct IsochroneArgsBuilder {
    /// Departure latitude
    #[arg(long, default_value_t = 46.20956654)]
    latitude: f64,
    /// Departure longitude
    #[arg(long, default_value_t = 6.13536000)]
    longitude: f64,
    /// Departure date and time
    #[arg(short, long, default_value_t = String::from("2025-04-10 15:36:00"))]
    departure_at: String,
    /// Maximum time of the isochrone in minutes
    #[arg(short, long, default_value_t = 60)]
    time_limit: i64,
    /// Time interval between two isochrones in minutes
    #[arg(short, long, default_value_t = 10)]
    interval: i64,
    /// Maximum number of connections
    #[arg(short, long, default_value_t = 10)]
    max_num_explorable_connections: i32,
    /// Number of starting points
    #[arg(short, long, default_value_t = 5)]
    num_starting_points: usize,
    /// Every stop within this walk in minutes is a starting point, in addition to the
    /// --num-starting-points closest ones
    #[arg(long, value_name = "MINUTES", default_value_t = crate::DEFAULT_MAX_START_WALK_MINUTES)]
    max_start_walk: i64,
    /// Verbose on or off
    #[arg(short, long, default_value_t = false)]
    verbose: bool,
}

impl IsochroneArgsBuilder {
    pub fn set_departure_at(mut self, departure_at: String) -> Self {
        self.departure_at = departure_at;
        self
    }

    pub fn finalize(self) -> RResult<IsochroneArgs> {
        let Self {
            latitude,
            longitude,
            departure_at,
            time_limit,
            interval,
            max_num_explorable_connections,
            num_starting_points,
            max_start_walk,
            verbose,
        } = self;

        Ok(IsochroneArgs {
            latitude,
            longitude,
            departure_at: NaiveDateTime::parse_from_str(&departure_at, "%Y-%m-%d %H:%M:%S")?,
            time_limit: Duration::minutes(time_limit),
            interval: Duration::minutes(interval),
            max_num_explorable_connections,
            num_starting_points,
            max_start_walk: Duration::minutes(max_start_walk),
            verbose,
        })
    }
}

#[derive(Parser, Debug, Clone)]
pub struct JourneyArgsBuilder {
    /// Departure stop id
    #[arg(long, default_value_t = 8587418)]
    departure_stop_id: i32,
    /// Arrival stop id
    #[arg(long, default_value_t = 8595120)]
    arrival_stop_id: i32,
    /// Departure date and time
    #[arg(short, long, default_value_t = String::from("2025-09-17 17:05:59"))]
    departure_at: String,
    /// Maximum number of connections
    #[arg(short, long, default_value_t = 10)]
    max_num_explorable_connections: i32,
    /// Verbose on or off
    #[arg(short, long, default_value_t = false)]
    verbose: bool,
}

impl JourneyArgsBuilder {
    pub fn finalize(self) -> RResult<JourneyArgs> {
        let Self {
            departure_stop_id,
            arrival_stop_id,
            departure_at,
            max_num_explorable_connections,
            verbose,
        } = self;

        Ok(JourneyArgs {
            departure_stop_id,
            arrival_stop_id,
            departure_at: NaiveDateTime::parse_from_str(&departure_at, "%Y-%m-%d %H:%M:%S")?,
            max_num_explorable_connections,
            verbose,
        })
    }
}

#[derive(Parser, Debug, Clone)]
pub struct ReverseJourneyArgsBuilder {
    /// Departure stop id
    #[arg(long, default_value_t = 8587418)]
    departure_stop_id: i32,
    /// Arrival stop id
    #[arg(long, default_value_t = 8595120)]
    arrival_stop_id: i32,
    /// Arrival date and time
    #[arg(short, long, default_value_t = String::from("2025-09-17 18:58:00"))]
    arrival_at: String,
    /// Maximum number of connections
    #[arg(short, long, default_value_t = 10)]
    max_num_explorable_connections: i32,
    /// Verbose on or off
    #[arg(short, long, default_value_t = false)]
    verbose: bool,
}

impl ReverseJourneyArgsBuilder {
    pub fn finalize(self) -> RResult<ReverseJourneyArgs> {
        let Self {
            departure_stop_id,
            arrival_stop_id,
            arrival_at,
            max_num_explorable_connections,
            verbose,
        } = self;

        Ok(ReverseJourneyArgs {
            departure_stop_id,
            arrival_stop_id,
            arrival_at: NaiveDateTime::parse_from_str(&arrival_at, "%Y-%m-%d %H:%M:%S")?,
            max_num_explorable_connections,
            verbose,
        })
    }
}

#[cfg(feature = "hectare")]
#[derive(Parser, Debug)]
pub struct IsochroneHectareArgsBuilder {
    /// Departure date and time
    #[arg(short, long, default_value_t = String::from("2025-04-10 07:30:00"))]
    departure_at: String,
    #[command(flatten)]
    routing: HectareRoutingArgs,
}

#[cfg(feature = "hectare")]
#[derive(Parser, Debug)]
pub struct HectareRoutingArgs {
    /// Maximum time of the isochrone in minutes
    #[arg(short, long, default_value_t = 60, value_parser = clap::value_parser!(i64).range(1..))]
    pub time_limit: i64,
    /// Maximum number of connections
    #[arg(short, long, default_value_t = 10)]
    pub max_num_explorable_connections: i32,
    /// Number of starting points
    #[arg(short, long, default_value_t = 5)]
    pub num_starting_points: usize,
    /// Every stop within this walk in minutes is a starting point, in addition to the
    /// --num-starting-points closest ones
    #[arg(long, value_name = "MINUTES", default_value_t = crate::DEFAULT_MAX_START_WALK_MINUTES)]
    pub max_start_walk: i64,
    /// Verbose on or off
    #[arg(short, long, default_value_t = false)]
    pub verbose: bool,
}

#[cfg(feature = "hectare")]
impl IsochroneHectareArgsBuilder {
    pub fn finalize(self) -> RResult<IsochroneHectareArgs> {
        Ok(IsochroneHectareArgs {
            departure_at: parse_hectare_time(&self.departure_at)?,
            time_limit: Duration::minutes(self.routing.time_limit),
            max_num_explorable_connections: self.routing.max_num_explorable_connections,
            num_starting_points: self.routing.num_starting_points,
            max_start_walk: Duration::minutes(self.routing.max_start_walk),
            verbose: self.routing.verbose,
        })
    }
}

#[cfg(feature = "hectare")]
fn parse_hectare_time(value: &str) -> Result<NaiveDateTime, chrono::ParseError> {
    NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S")
}

#[derive(Parser, Debug, Clone)]
pub struct ReverseIsochroneArgsBuilder {
    /// Destination latitude
    #[arg(long, default_value_t = 46.20956654)]
    latitude: f64,
    /// Destination longitude
    #[arg(long, default_value_t = 6.13536000)]
    longitude: f64,
    /// Arrival date and time
    #[arg(short, long, default_value_t = String::from("2025-04-10 15:36:00"))]
    arrival_at: String,
    /// Maximum time of the isochrone in minutes
    #[arg(short, long, default_value_t = 60)]
    time_limit: i64,
    /// Time interval between two isochrones in minutes
    #[arg(short, long, default_value_t = 10)]
    interval: i64,
    /// Maximum number of connections
    #[arg(short, long, default_value_t = 10)]
    max_num_explorable_connections: i32,
    /// Number of starting points
    #[arg(short, long, default_value_t = 5)]
    num_starting_points: usize,
    /// Every stop within this walk in minutes is a starting point, in addition to the
    /// --num-starting-points closest ones
    #[arg(long, value_name = "MINUTES", default_value_t = crate::DEFAULT_MAX_START_WALK_MINUTES)]
    max_start_walk: i64,
    /// Verbose on or off
    #[arg(short, long, default_value_t = false)]
    verbose: bool,
}

impl ReverseIsochroneArgsBuilder {
    pub fn finalize(self) -> RResult<ReverseIsochroneArgs> {
        let Self {
            latitude,
            longitude,
            arrival_at,
            time_limit,
            interval,
            max_num_explorable_connections,
            num_starting_points,
            max_start_walk,
            verbose,
        } = self;

        Ok(ReverseIsochroneArgs {
            latitude,
            longitude,
            arrival_at: NaiveDateTime::parse_from_str(&arrival_at, "%Y-%m-%d %H:%M:%S")?,
            time_limit: Duration::minutes(time_limit),
            interval: Duration::minutes(interval),
            max_num_explorable_connections,
            num_starting_points,
            max_start_walk: Duration::minutes(max_start_walk),
            verbose,
        })
    }
}

#[derive(Subcommand)]
pub enum Mode {
    /// Serve mode to a given port
    Serve {
        /// IPv4 address to listen on
        #[arg(short, long, default_value_t = Ipv4Addr::new(0, 0, 0, 0))]
        address: Ipv4Addr,

        /// Port exposed on the server
        #[arg(short, long, value_parser = clap::value_parser!(u16), num_args = 1.., default_values_t = [8100u16])]
        ports: Vec<u16>,
    },
    /// Debug mode used to check if the examples still run
    Debug,
    /// Journey mode to find a journey between two stop ids departing at a given time
    Journey {
        #[command(flatten)]
        journey_args: JourneyArgsBuilder,
    },
    /// Reverse Journey mode to find latest departure
    ReverseJourney {
        #[command(flatten)]
        reverse_journey_args: ReverseJourneyArgsBuilder,
    },
    /// Compare between two years for the optimal isochrone for a given duration
    Compare {
        #[command(flatten)]
        isochrone_args: IsochroneArgsBuilder,
        /// Second departure date and time
        #[arg(short, long, default_value_t = String::from("2025-04-11 15:36:00"))]
        old_departure_at: String,
        /// Display mode of the isochrones: circles or contour_line
        #[arg(long, default_value_t = IsochroneDisplayMode::Circles)]
        mode: IsochroneDisplayMode,
        /// The +/- duration in which to find the optimal isochrone (in minutes)
        #[arg(long, default_value_t = 30)]
        delta_time: i64,
    },
    /// Compute the optimal isochrones (largest surface)
    Optimal {
        #[command(flatten)]
        isochrone_args: IsochroneArgsBuilder,
        /// The +/- duration in which to find the optimal isochrone (in minutes)
        #[arg(long, default_value_t = 30)]
        delta_time: i64,
        /// Display mode of the isochrones: circles or contour_line
        #[arg(long, default_value_t = IsochroneDisplayMode::Circles)]
        mode: IsochroneDisplayMode,
    },
    /// Compute the worst isochrones (smallest surface)
    Worst {
        #[command(flatten)]
        isochrone_args: IsochroneArgsBuilder,
        /// The +/- duration in which to find the worst isochrone (in minutes)
        #[arg(long, default_value_t = 30)]
        delta_time: i64,
        /// Display mode of the isochrones: circles or contour_line
        #[arg(long, default_value_t = IsochroneDisplayMode::Circles)]
        mode: IsochroneDisplayMode,
    },
    /// Single isochrone at a specific location and date-time
    Simple {
        #[command(flatten)]
        isochrone_args: IsochroneArgsBuilder,
        /// Display mode of the isochrones: circles or contour_line
        #[arg(long, default_value_t = IsochroneDisplayMode::Circles)]
        mode: IsochroneDisplayMode,
    },
    /// Average surface isochrone given a specific location, date-time, and duration
    Average {
        #[command(flatten)]
        isochrone_args: IsochroneArgsBuilder,
        /// The +/- duration on which to compute the average (in minutes)
        #[arg(long, default_value_t = 30)]
        delta_time: i64,
    },
    /// Reverse isochrone: find all origins from which a destination can be reached
    ReverseSimple {
        #[command(flatten)]
        isochrone_args: ReverseIsochroneArgsBuilder,
        /// Display mode of the isochrones: circles or contour_line
        #[arg(long, default_value_t = IsochroneDisplayMode::Circles)]
        mode: IsochroneDisplayMode,
    },
    /// Reverse optimal isochrone (largest surface)
    ReverseOptimal {
        #[command(flatten)]
        isochrone_args: ReverseIsochroneArgsBuilder,
        /// The +/- duration on which to compute the optimal (in minutes)
        #[arg(long, default_value_t = 30)]
        delta_time: i64,
        /// Display mode of the isochrones: circles or contour_line
        #[arg(long, default_value_t = IsochroneDisplayMode::Circles)]
        mode: IsochroneDisplayMode,
    },
    /// Reverse average isochrone
    ReverseAverage {
        #[command(flatten)]
        isochrone_args: ReverseIsochroneArgsBuilder,
        /// The +/- duration on which to compute the average (in minutes)
        #[arg(long, default_value_t = 30)]
        delta_time: i64,
    },
    /// Surface per Hectare
    #[cfg(feature = "hectare")]
    Hectare {
        #[command(flatten)]
        isochrone_args: IsochroneHectareArgsBuilder,
        /// The +/- duration on which to compute the average (in minutes)
        #[arg(long, default_value_t = 30)]
        delta_time: i64,
        /// The URL from where to download the necessary data for the Hectare computations
        #[arg(short, long, default_value_t = String::from("https://dam-api.bfs.admin.ch/hub/api/dam/assets/32686751/master"))]
        url: String,
    },
    /// Reverse optimal isochrone per hectare (largest surface)
    #[cfg(feature = "hectare")]
    HectareReverse {
        /// Arrival date and time
        #[arg(short, long, default_value = "2025-04-10 07:30:00", value_parser = parse_hectare_time)]
        arrival_at: NaiveDateTime,
        #[command(flatten)]
        routing: HectareRoutingArgs,
        /// The +/- duration on which to compute the optimal (in minutes)
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(i64).range(1..))]
        delta_time: i64,
        /// The URL or path to the CSV containing the number of jobs per hectare
        #[arg(
            short,
            long,
            default_value = "https://data.geo.admin.ch/ch.bfs.betriebszaehlungen/betriebszaehlungen_2024/betriebszaehlungen_2024_ha_2056.csv"
        )]
        url: String,
    },
}

#[derive(Parser)]
#[command(version, about, long_about = None)]
pub struct Cli {
    /// Prefix path for the cache, when absent defaults to "./"
    #[arg(short, long)]
    pub cache_prefix: Option<String>,
    /// Force to rebuild the cache
    #[arg(short, long, default_value_t = false)]
    pub force_rebuild: bool,
    /// Maximum number of cores used, all of them if 0
    #[arg(long, default_value_t = 4)]
    pub num_threads: usize,
    #[command(flatten)]
    pub walk: WalkNetworkArgs,
    /// What mode is used
    #[command(subcommand)]
    pub mode: Mode,
}

/// How to walk before the first vehicle and after the last one (in a straight line unless
/// `--walk-network` is given).
#[derive(Args, Debug, Clone)]
pub struct WalkNetworkArgs {
    /// Walk along the OpenStreetMap network before the first and after the last vehicle, instead
    /// of in a straight line. Takes a Geofabrik extract, by URL or as a file downloaded from there
    /// (`--walk-network=<URL or path>`), Switzerland by default
    #[cfg(feature = "walk-network")]
    #[arg(long, value_name = "PBF", num_args = 0..=1, require_equals = true, default_missing_value = crate::SWITZERLAND_PBF_URL)]
    pub walk_network: Option<String>,
    /// With --walk-network, how far in meters an isochrone reaches beyond the walking network
    #[cfg(feature = "walk-network")]
    #[arg(long, value_name = "METERS", default_value_t = crate::DEFAULT_MAX_OFFROAD_DISTANCE_M, requires = "walk_network")]
    pub max_offroad_distance: f64,
    /// With --walk-network, the network also covers the stops abroad that public transport reaches
    /// within this time in minutes (beyond, isochrones walk in straight lines). 0 keeps the given
    /// extract only
    #[cfg(feature = "walk-network")]
    #[arg(long, value_name = "MINUTES", default_value_t = crate::DEFAULT_WALK_NETWORK_REACH_MINUTES, requires = "walk_network")]
    pub walk_network_reach: i64,
}

#[cfg(all(test, feature = "walk-network"))]
mod walk_network_args_tests {
    use clap::Parser;

    use super::Cli;

    #[test]
    fn the_walk_network_reaches_60_minutes_abroad_unless_told_otherwise() {
        let cli = Cli::try_parse_from(["hrdf", "--walk-network", "debug"]).unwrap();
        assert_eq!(
            cli.walk.walk_network.as_deref(),
            Some(crate::SWITZERLAND_PBF_URL)
        );
        assert_eq!(cli.walk.walk_network_reach, 60);

        let cli = Cli::try_parse_from([
            "hrdf",
            "--walk-network",
            "--walk-network-reach",
            "120",
            "debug",
        ])
        .unwrap();
        assert_eq!(cli.walk.walk_network_reach, 120);
    }

    #[test]
    fn the_reach_of_the_walk_network_needs_the_walk_network() {
        assert!(Cli::try_parse_from(["hrdf", "--walk-network-reach", "120", "debug"]).is_err());
        let cli = Cli::try_parse_from(["hrdf", "debug"]).unwrap();
        assert!(cli.walk.walk_network.is_none());
    }
}
