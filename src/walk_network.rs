mod coverage;
mod dijkstra;
mod graph;
mod osm;
mod rides;

use std::{
    io::Write,
    path::{Path, PathBuf},
};

use chrono::Duration;
use hrdf_parser::{CoordinateSystem, Coordinates, DataStorage, Model};
use kd_tree::{KdPoint, KdTree};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    RResult, error::RError, isochrone::constants::WALKING_SPEED_IN_KILOMETERS_PER_HOUR,
    isochrone::utils::wgs84_to_lv95, utils::is_url,
};

pub use coverage::CoverageArea;
use coverage::walk_radius_m;
use coverage::{
    GEOFABRIK_INDEX_URL, geofabrik_extract_boundary, geofabrik_extract_boundary_of_updates,
    is_geofabrik_url,
};
use graph::MIN_COMPONENT_NODES;
pub use graph::WalkGraph;
use osm::{ExtractHeader, OsmData};
use rides::RideGraph;

/// Stops at most this far from the Swiss network count as Swiss when finding the shortest rides
/// from and to Switzerland (the snapping distance of stops).
const SWISS_STOP_DISTANCE_M: f64 = 300.0;

/// Beyond this distance from the bounding box of a network, the distance of a stop to the network
/// is not searched exactly: walking it takes over 12 h, far more than the longest isochrone.
const EXACT_DISTANCE_LIMIT_M: f64 = 50_000.0;

/// Default time in minutes within which the walking network reaches the stops beyond Switzerland.
pub const DEFAULT_WALK_NETWORK_REACH_MINUTES: i64 = 60;

/// OpenStreetMap extract of Switzerland.
pub const SWITZERLAND_PBF_URL: &str =
    "https://download.geofabrik.de/europe/switzerland-latest.osm.pbf";

/// Bump when the graph format or the way it is built changes, to invalidate old caches.
const CACHE_FORMAT_VERSION: u32 = 5;

/// A graph node in the spatial index.
#[derive(Debug, Serialize, Deserialize)]
struct NodePoint {
    /// LV95 (easting, northing).
    position: [f64; 2],
    node: u32,
}

impl KdPoint for NodePoint {
    type Scalar = f64;
    type Dim = typenum::U2;

    fn at(&self, k: usize) -> f64 {
        self.position[k]
    }
}

fn position(coordinates: Coordinates) -> [f64; 2] {
    [
        coordinates.easting().expect("Wrong coordinate system"),
        coordinates.northing().expect("Wrong coordinate system"),
    ]
}

/// Pedestrian street network built from OpenStreetMap data, used for the walks before the first
/// vehicle and after the last one of a public transport journey (instead of straight lines).
#[derive(Debug, Serialize, Deserialize)]
pub struct WalkNetwork {
    graph: WalkGraph,
    index: KdTree<NodePoint>,
    /// Where the network has all foot ways (beyond, walks are in a straight line).
    coverage: CoverageArea,
}

impl WalkNetwork {
    /// The network of `graph`, which has all foot ways within `coverage`.
    pub fn from_graph(graph: WalkGraph, coverage: CoverageArea) -> Self {
        let points = graph
            .all_coordinates()
            .iter()
            .enumerate()
            .map(|(node, &c)| NodePoint {
                position: position(c),
                node: node as u32,
            })
            .collect();
        Self {
            graph,
            index: KdTree::build_by_ordered_float(points),
            coverage,
        }
    }

    /// Where the network has all foot ways.
    pub fn coverage(&self) -> &CoverageArea {
        &self.coverage
    }

    pub fn with_coverage(self, coverage: CoverageArea) -> Self {
        Self { coverage, ..self }
    }

    fn from_osm(data: OsmData, coverage: CoverageArea) -> Self {
        log::info!("Building walking graph...");
        let graph = WalkGraph::build(&data.ways, &data.node_coordinates, MIN_COMPONENT_NODES);
        drop(data);
        log::info!(
            "Walking graph has {} nodes and {} edges",
            graph.num_nodes(),
            graph.num_edges()
        );
        Self::from_graph(graph, coverage)
    }

    /// Loads the network from the cache, or builds it from a Geofabrik extract and caches it. The
    /// extract is a download URL (downloaded first), or a file downloaded from there, which its
    /// header names. Only Geofabrik extracts are read: their boundary, in Geofabrik's index, is
    /// where the network has all foot ways.
    pub async fn try_new(
        pbf_url_or_path: &str,
        force_rebuild_cache: bool,
        cache_prefix: Option<String>,
    ) -> RResult<Self> {
        let header = geofabrik_file_header(pbf_url_or_path)?;
        let cache_dir = PathBuf::from(cache_prefix.unwrap_or("./".to_string()));
        let source_hash = hex::encode(Sha256::digest(source_key(pbf_url_or_path, header.as_ref())));
        let cache_path = cache_dir.join(format!(
            "walk_network_v{CACHE_FORMAT_VERSION}_{source_hash}.cache"
        ));

        if !force_rebuild_cache && let Some(network) = Self::load_cached(&cache_path) {
            return Ok(network);
        }

        let index = geofabrik_index(&cache_dir, force_rebuild_cache).await?;
        let boundary = match &header {
            None => geofabrik_extract_boundary(&index, pbf_url_or_path)?,
            Some(header) => geofabrik_extract_boundary_of_updates(&index, &header.updates_url)?,
        }
        .ok_or_else(|| RError::NotGeofabrikExtract(pbf_url_or_path.to_string()))?;
        let data = OsmData::read(&local_pbf(&cache_dir, pbf_url_or_path).await?)?;
        let network = Self::from_osm(data, CoverageArea::from_polygon(&boundary));
        network.save(&cache_path)?;
        Ok(network)
    }

    /// Like [`Self::try_new`], but the network also reaches beyond the extract (Switzerland), to
    /// the foot ways around the HRDF stops that can be reached within `time_limit`. Around each
    /// stop, they reach as far as one can walk in the time left after the shortest public
    /// transport ride between it and Switzerland in the timetable (or the walk to it from the
    /// Swiss network, if shorter). They are read from the Geofabrik extracts of Europe, which are
    /// downloaded as needed.
    pub async fn try_new_reaching(
        pbf_url_or_path: &str,
        data_storage: &DataStorage,
        time_limit: Duration,
        force_rebuild_cache: bool,
        cache_prefix: Option<String>,
    ) -> RResult<Self> {
        let cache_dir = PathBuf::from(cache_prefix.clone().unwrap_or("./".to_string()));
        let minutes = time_limit.num_minutes();

        let switzerland = Self::try_new(pbf_url_or_path, force_rebuild_cache, cache_prefix).await?;
        let elapsed = switzerland.times_to_reach_stops(data_storage);

        let mut hasher = Sha256::new();
        hasher.update(source_key(
            pbf_url_or_path,
            geofabrik_file_header(pbf_url_or_path)?.as_ref(),
        ));
        let mut keys: Vec<(i64, i64, i64)> = elapsed
            .iter()
            .map(|(_, p, t)| {
                (
                    p.easting().unwrap().round() as i64,
                    p.northing().unwrap().round() as i64,
                    t.num_seconds(),
                )
            })
            .collect();
        keys.sort_unstable();
        for (e, n, t) in keys {
            hasher.update(e.to_le_bytes());
            hasher.update(n.to_le_bytes());
            hasher.update(t.to_le_bytes());
        }
        let prefix = format!(
            "walk_network_v{CACHE_FORMAT_VERSION}_rides_{}",
            hex::encode(hasher.finalize())
        );
        let cache_path = cache_dir.join(format!("{prefix}_{minutes}min.cache"));
        if !force_rebuild_cache && let Some(network) = Self::load_cached(&cache_path) {
            return Ok(network);
        }

        let area = CoverageArea::around(
            elapsed
                .iter()
                .filter_map(|&(_, p, t)| Some((p, walk_radius_m(time_limit, t)?))),
        );
        log::info!(
            "The walk around the stops covers {:.0} km² (Switzerland included)",
            area.area_km2()
        );
        let network_coverage = switzerland.coverage;
        drop(switzerland.graph);
        drop(switzerland.index);
        Self::build_beyond_switzerland(
            pbf_url_or_path,
            area,
            network_coverage,
            &cache_dir,
            force_rebuild_cache,
            &cache_path,
        )
        .await
    }

    /// For every HRDF stop (id, LV95 position), a lower bound of the time to get there from
    /// Switzerland or back: the shortest ride between it and a stop on this (Swiss) network, or
    /// the walk from this network to it if shorter.
    fn times_to_reach_stops(
        &self,
        data_storage: &DataStorage,
    ) -> Vec<(i32, Coordinates, Duration)> {
        // The nearest-node search is slow for stops far outside the network, and their exact
        // distance does not matter there: the distance to the network's bounding box (a lower
        // bound) already makes the walk longer than any isochrone.
        let (mut min_e, mut min_n, mut max_e, mut max_n) = (
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        );
        for c in self.graph.all_coordinates() {
            let (e, n) = (c.easting().unwrap(), c.northing().unwrap());
            (min_e, min_n, max_e, max_n) = (min_e.min(e), min_n.min(n), max_e.max(e), max_n.max(n));
        }
        let distance_to_network = |position: Coordinates| {
            let (e, n) = (position.easting().unwrap(), position.northing().unwrap());
            let outside = (min_e - e)
                .max(e - max_e)
                .max(0.0)
                .hypot((min_n - n).max(n - max_n).max(0.0));
            if outside > EXACT_DISTANCE_LIMIT_M {
                Some(outside)
            } else {
                self.nearest_node(position, f64::INFINITY)
                    .map(|(_, distance)| distance)
            }
        };

        let stops: Vec<(i32, Coordinates, f64)> = data_storage
            .stops()
            .entries()
            .into_iter()
            .filter_map(|stop| {
                let wgs84 = stop.wgs84_coordinates()?;
                let (easting, northing) = wgs84_to_lv95(wgs84.latitude()?, wgs84.longitude()?);
                let position = Coordinates::new(CoordinateSystem::LV95, easting, northing);
                Some((stop.id(), position, distance_to_network(position)?))
            })
            .collect();

        // Stops on the Swiss network are where journeys from or to Switzerland start or end.
        let seeds: Vec<i32> = stops
            .iter()
            .filter(|(_, _, distance)| *distance <= SWISS_STOP_DISTANCE_M)
            .map(|(id, _, _)| *id)
            .collect();
        let started = std::time::Instant::now();
        let rides = RideGraph::new(data_storage).shortest_times(&seeds);
        log::info!(
            "Shortest rides from or to {} Swiss stops reach {} stops ({:.1?})",
            seeds.len(),
            rides.len(),
            started.elapsed()
        );

        let walk_speed_mps = WALKING_SPEED_IN_KILOMETERS_PER_HOUR / 3.6;
        stops
            .iter()
            .map(|&(id, position, distance)| {
                let walk = Duration::seconds((distance / walk_speed_mps) as i64);
                let ride = rides.get(&id).copied().unwrap_or(walk);
                (id, position, ride.min(walk))
            })
            .collect()
    }

    /// Switzerland plus the foot ways of the Geofabrik extracts within `area`, saved to
    /// `cache_path`.
    async fn build_beyond_switzerland(
        pbf_url_or_path: &str,
        area: CoverageArea,
        mut network_coverage: CoverageArea,
        cache_dir: &Path,
        force_rebuild_cache: bool,
        cache_path: &Path,
    ) -> RResult<Self> {
        let index = geofabrik_index(cache_dir, force_rebuild_cache).await?;
        let extracts = area.geofabrik_extracts(&index)?;
        log::info!(
            "{} Geofabrik extracts are needed: {extracts:?}",
            extracts.len()
        );

        let mut data = OsmData::read(&local_pbf(cache_dir, pbf_url_or_path).await?)?;
        for url in &extracts {
            let path = local_pbf(cache_dir, url).await?;
            data.add(&path, |coordinates| area.contains(coordinates))?;
        }
        network_coverage.extend(&area);
        drop(area);

        let network = Self::from_osm(data, network_coverage);
        network.save(cache_path)?;
        Ok(network)
    }

    /// The network in the cache, if there is one that can be read (else it is rebuilt).
    fn load_cached(cache_path: &Path) -> Option<Self> {
        if !cache_path.exists() {
            return None;
        }
        match Self::load(cache_path) {
            Ok(network) => Some(network),
            Err(err) => {
                log::warn!(
                    "Rebuilding the walking network, {} can't be read: {err}",
                    cache_path.display()
                );
                None
            }
        }
    }

    fn load(cache_path: &Path) -> RResult<Self> {
        log::info!("Loading walking network from {}...", cache_path.display());
        let data = std::fs::read(cache_path)?;
        Ok(postcard::from_bytes(&data)?)
    }

    /// Writes to a temporary file first, so that an interrupted write leaves no partial cache.
    fn save(&self, cache_path: &Path) -> RResult<()> {
        let partial = cache_path.with_extension("part");
        std::fs::write(&partial, postcard::to_stdvec(self)?)?;
        std::fs::rename(&partial, cache_path)?;
        Ok(())
    }

    pub fn graph(&self) -> &WalkGraph {
        &self.graph
    }

    /// Nearest graph node to `coordinates` (LV95) and its distance in meters, if it is closer
    /// than `max_distance_m`.
    pub fn nearest_node(
        &self,
        coordinates: Coordinates,
        max_distance_m: f64,
    ) -> Option<(u32, f64)> {
        let query = position(coordinates);
        let nearest = self.index.nearest(&query)?;
        let distance = nearest.squared_distance.sqrt();
        (distance <= max_distance_m).then_some((nearest.item.node, distance))
    }
}

/// A network made of a single path through `points` (LV95), for tests.
#[cfg(test)]
pub(crate) fn path_network(points: &[Coordinates]) -> WalkNetwork {
    let coordinates: rustc_hash::FxHashMap<i64, Coordinates> = points
        .iter()
        .enumerate()
        .map(|(i, &c)| (i as i64, c))
        .collect();
    ways_network(&coordinates, &[((0..points.len() as i64).collect(), 1.0)])
}

/// A network made of ways (node ids, speed factor) through the given nodes (LV95), for tests.
/// As in an OSM extract, ways sharing a node are connected there, and nodes missing from
/// `coordinates` split the ways. It has no area with all foot ways: the tests that need one give
/// it with [`WalkNetwork::with_coverage`].
#[cfg(test)]
pub(crate) fn ways_network(
    coordinates: &rustc_hash::FxHashMap<i64, Coordinates>,
    ways: &[(Vec<i64>, f64)],
) -> WalkNetwork {
    let ways: Vec<_> = ways
        .iter()
        .map(|(nodes, speed_factor)| osm::FootWay {
            nodes: nodes.clone(),
            speed_factor: *speed_factor,
        })
        .collect();
    WalkNetwork::from_graph(
        WalkGraph::build(&ways, coordinates, 1),
        CoverageArea::default(),
    )
}

/// Geofabrik's index of its extracts (downloaded once to the cache directory).
async fn geofabrik_index(cache_dir: &Path, force_download: bool) -> RResult<String> {
    let index_path = cache_dir.join("geofabrik_index_v1.json");
    if force_download || !index_path.exists() {
        download(GEOFABRIK_INDEX_URL, &index_path).await?;
    }
    Ok(std::fs::read_to_string(&index_path)?)
}

/// The path of a PBF file, downloaded to the cache directory first if it is a URL.
async fn local_pbf(cache_dir: &Path, pbf_url_or_path: &str) -> RResult<String> {
    if !is_url(pbf_url_or_path) {
        return Ok(pbf_url_or_path.to_string());
    }
    let source_hash = hex::encode(Sha256::digest(pbf_url_or_path.as_bytes()));
    let pbf_path = cache_dir.join(format!("{source_hash}.osm.pbf"));
    if !pbf_path.exists() {
        download(pbf_url_or_path, &pbf_path).await?;
    }
    Ok(pbf_path.to_string_lossy().to_string())
}

/// Checks that a source is a Geofabrik extract: a download URL of one, or a file whose header
/// names one. Returns the header of a file (`None` for a URL).
fn geofabrik_file_header(pbf_url_or_path: &str) -> RResult<Option<ExtractHeader>> {
    let not_geofabrik = || RError::NotGeofabrikExtract(pbf_url_or_path.to_string());
    if is_url(pbf_url_or_path) {
        return if is_geofabrik_url(pbf_url_or_path) {
            Ok(None)
        } else {
            Err(not_geofabrik())
        };
    }
    osm::extract_header(pbf_url_or_path)?
        .filter(|header| is_geofabrik_url(&header.updates_url))
        .map(Some)
        .ok_or_else(not_geofabrik)
}

/// What names a source in the cache keys: its URL, or for a file its path and the time of its
/// data, so that a newer download under the same path is read again.
fn source_key(pbf_url_or_path: &str, header: Option<&ExtractHeader>) -> Vec<u8> {
    let mut key = pbf_url_or_path.as_bytes().to_vec();
    if let Some(timestamp) = header.and_then(|header| header.timestamp) {
        key.extend(timestamp.to_le_bytes());
    }
    key
}

/// Streams a (large) file to disk.
async fn download(url: &str, path: &Path) -> RResult<()> {
    log::info!("Downloading {url} to {}...", path.display());
    let partial = path.with_extension("part");
    let mut response = reqwest::get(url).await?.error_for_status()?;
    let mut file = std::fs::File::create(&partial)?;
    while let Some(chunk) = response.chunk().await? {
        file.write_all(&chunk)?;
    }
    file.flush()?;
    std::fs::rename(&partial, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::graph::tests::lv95;
    use super::osm::FootWay;
    use super::*;
    use rustc_hash::FxHashMap;

    fn network() -> WalkNetwork {
        let coordinates = FxHashMap::from_iter([(1, lv95(0.0, 0.0)), (2, lv95(40.0, 0.0))]);
        let ways = [FootWay {
            nodes: vec![1, 2],
            speed_factor: 1.0,
        }];
        WalkNetwork::from_graph(
            WalkGraph::build(&ways, &coordinates, 1),
            CoverageArea::default(),
        )
    }

    #[test]
    fn nearest_node_respects_the_maximum_distance() {
        let network = network();
        let (node, distance) = network.nearest_node(lv95(35.0, 3.0), 10.0).unwrap();
        assert_eq!(
            network.graph().coordinates(node).easting(),
            lv95(40.0, 0.0).easting()
        );
        assert!((distance - 34.0f64.sqrt()).abs() < 1e-9);
        assert!(network.nearest_node(lv95(20.0, 300.0), 100.0).is_none());
    }

    #[tokio::test]
    async fn only_geofabrik_urls_are_downloaded() {
        let source = "https://example.com/switzerland-latest.osm.pbf";
        let result = WalkNetwork::try_new(source, false, None).await;
        assert!(matches!(result, Err(RError::NotGeofabrikExtract(_))));
    }

    /// An OSM PBF file made of a header block only, with these replication tags.
    fn header_only_pbf(updates_url: Option<&str>, timestamp: i64) -> Vec<u8> {
        fn varint(mut value: u64, out: &mut Vec<u8>) {
            while value >= 0x80 {
                out.push(value as u8 | 0x80);
                value >>= 7;
            }
            out.push(value as u8);
        }
        fn bytes_field(field: u64, bytes: &[u8], out: &mut Vec<u8>) {
            varint(field << 3 | 2, out);
            varint(bytes.len() as u64, out);
            out.extend(bytes);
        }
        fn varint_field(field: u64, value: u64, out: &mut Vec<u8>) {
            varint(field << 3, out);
            varint(value, out);
        }
        let mut header = Vec::new();
        bytes_field(4, b"OsmSchema-V0.6", &mut header);
        varint_field(32, timestamp as u64, &mut header);
        if let Some(url) = updates_url {
            bytes_field(34, url.as_bytes(), &mut header);
        }
        let mut blob = Vec::new();
        bytes_field(1, &header, &mut blob);
        varint_field(2, header.len() as u64, &mut blob);
        let mut blob_header = Vec::new();
        bytes_field(1, b"OSMHeader", &mut blob_header);
        varint_field(3, blob.len() as u64, &mut blob_header);
        let mut file = (blob_header.len() as u32).to_be_bytes().to_vec();
        file.extend(blob_header);
        file.extend(blob);
        file
    }

    #[test]
    fn local_files_are_read_when_their_header_names_a_geofabrik_extract() {
        let dir = std::env::temp_dir().join(format!("walk_network_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str, updates_url: Option<&str>, timestamp: i64| {
            let path = dir.join(name).to_string_lossy().to_string();
            std::fs::write(&path, header_only_pbf(updates_url, timestamp)).unwrap();
            path
        };
        let swiss = "https://download.geofabrik.de/europe/switzerland/updates";

        let renamed = file("renamed.osm.pbf", Some(swiss), 1_766_000_000);
        let header = geofabrik_file_header(&renamed).unwrap().unwrap();
        assert_eq!(header.updates_url, swiss);
        // A newer download under the same path has another cache key.
        let newer = geofabrik_file_header(&file("newer.osm.pbf", Some(swiss), 1_766_086_400))
            .unwrap()
            .unwrap();
        assert_ne!(
            source_key(&renamed, Some(&header)),
            source_key(&renamed, Some(&newer))
        );

        for path in [
            file("no_header.osm.pbf", None, 1_766_000_000),
            file(
                "elsewhere.osm.pbf",
                Some("https://example.com/switzerland/updates"),
                1_766_000_000,
            ),
        ] {
            assert!(
                matches!(
                    geofabrik_file_header(&path),
                    Err(RError::NotGeofabrikExtract(_))
                ),
                "{path}"
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cache_round_trip_keeps_the_network() {
        let network = network();
        let bytes = postcard::to_stdvec(&network).unwrap();
        let loaded: WalkNetwork = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(loaded.graph().num_nodes(), network.graph().num_nodes());
        assert_eq!(loaded.graph().num_edges(), network.graph().num_edges());
        assert_eq!(
            loaded.nearest_node(lv95(1.0, 1.0), 5.0).map(|(n, _)| n),
            network.nearest_node(lv95(1.0, 1.0), 5.0).map(|(n, _)| n)
        );
    }

    #[test]
    fn an_unreadable_cache_is_rebuilt_instead_of_failing() {
        let dir = std::env::temp_dir().join(format!("walk_network_cache_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cache_path = dir.join("walk_network.cache");

        let bytes = postcard::to_stdvec(&network()).unwrap();
        std::fs::write(&cache_path, &bytes[..bytes.len() / 2]).unwrap();
        assert!(WalkNetwork::load_cached(&cache_path).is_none());

        network().save(&cache_path).unwrap();
        assert!(!cache_path.with_extension("part").exists());
        assert!(WalkNetwork::load_cached(&cache_path).is_some());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test_log::test(tokio::test)]
    #[ignore = "requires downloading the OSM extract of Switzerland (~500 MB)"]
    async fn switzerland_walk_network_builds_and_reloads_from_cache() {
        use crate::isochrone::utils::wgs84_to_lv95;
        use hrdf_parser::CoordinateSystem;
        use std::time::Instant;

        let started = Instant::now();
        let network = WalkNetwork::try_new(SWITZERLAND_PBF_URL, false, None)
            .await
            .unwrap();
        log::info!(
            "Walking network ready in {:.2?}: {} nodes, {} edges",
            started.elapsed(),
            network.graph().num_nodes(),
            network.graph().num_edges()
        );
        assert!(network.graph().num_nodes() > 1_000_000);

        // Bern station square and Geneva Cornavin are on the walking network.
        for (latitude, longitude) in [(46.94885, 7.43913), (46.21016, 6.14243)] {
            let (easting, northing) = wgs84_to_lv95(latitude, longitude);
            let c = Coordinates::new(CoordinateSystem::LV95, easting, northing);
            assert!(
                network.nearest_node(c, 50.0).is_some(),
                "no walking node within 50 m of ({latitude}, {longitude})"
            );
        }

        let started = Instant::now();
        let reloaded = WalkNetwork::try_new(SWITZERLAND_PBF_URL, false, None)
            .await
            .unwrap();
        log::info!("Reloaded from cache in {:.2?}", started.elapsed());
        assert_eq!(reloaded.graph().num_nodes(), network.graph().num_nodes());
    }
}
