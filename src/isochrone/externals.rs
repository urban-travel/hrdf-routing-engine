use std::env;
#[cfg(feature = "hectare")]
use std::fs;
use std::fs::File;
use std::io::{BufReader, Cursor};
use std::path::Path;

use geo::{BooleanOps, MultiPolygon, Polygon};
use geojson::{FeatureCollection, GeoJson};
#[cfg(feature = "hectare")]
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

#[cfg(feature = "hectare")]
use zip::ZipArchive;

use crate::RResult;

#[cfg(feature = "hectare")]
use super::utils::lv95_to_wgs84;

pub const LAKES_GEOJSON_URLS: [&str; 20] = [
    "https://raw.githubusercontent.com/ZHB/switzerland-geojson/05cc91014860ddd8a6c1704f4a421f1e9b1f0080/lakes/lake-baldegg.geojson",
    "https://raw.githubusercontent.com/ZHB/switzerland-geojson/05cc91014860ddd8a6c1704f4a421f1e9b1f0080/lakes/lake-biel.geojson",
    "https://raw.githubusercontent.com/ZHB/switzerland-geojson/05cc91014860ddd8a6c1704f4a421f1e9b1f0080/lakes/lake-brienz.geojson",
    "https://raw.githubusercontent.com/ZHB/switzerland-geojson/05cc91014860ddd8a6c1704f4a421f1e9b1f0080/lakes/lake-constance.geojson",
    "https://raw.githubusercontent.com/ZHB/switzerland-geojson/05cc91014860ddd8a6c1704f4a421f1e9b1f0080/lakes/lake-geneva.geojson",
    "https://raw.githubusercontent.com/ZHB/switzerland-geojson/05cc91014860ddd8a6c1704f4a421f1e9b1f0080/lakes/lake-hallwil.geojson",
    "https://raw.githubusercontent.com/ZHB/switzerland-geojson/05cc91014860ddd8a6c1704f4a421f1e9b1f0080/lakes/lake-lac-de-joux.geojson",
    "https://raw.githubusercontent.com/ZHB/switzerland-geojson/05cc91014860ddd8a6c1704f4a421f1e9b1f0080/lakes/lake-lucerne.geojson",
    "https://raw.githubusercontent.com/ZHB/switzerland-geojson/05cc91014860ddd8a6c1704f4a421f1e9b1f0080/lakes/lake-lugano.geojson",
    "https://raw.githubusercontent.com/ZHB/switzerland-geojson/05cc91014860ddd8a6c1704f4a421f1e9b1f0080/lakes/lake-maggiore.geojson",
    "https://raw.githubusercontent.com/ZHB/switzerland-geojson/05cc91014860ddd8a6c1704f4a421f1e9b1f0080/lakes/lake-morat.geojson",
    "https://raw.githubusercontent.com/ZHB/switzerland-geojson/05cc91014860ddd8a6c1704f4a421f1e9b1f0080/lakes/lake-neuchatel.geojson",
    "https://raw.githubusercontent.com/ZHB/switzerland-geojson/05cc91014860ddd8a6c1704f4a421f1e9b1f0080/lakes/lake-of-gruyere.geojson",
    "https://raw.githubusercontent.com/ZHB/switzerland-geojson/05cc91014860ddd8a6c1704f4a421f1e9b1f0080/lakes/lake-sarnen.geojson",
    "https://raw.githubusercontent.com/ZHB/switzerland-geojson/05cc91014860ddd8a6c1704f4a421f1e9b1f0080/lakes/lake-sempach.geojson",
    "https://raw.githubusercontent.com/ZHB/switzerland-geojson/05cc91014860ddd8a6c1704f4a421f1e9b1f0080/lakes/lake-sihl.geojson",
    "https://raw.githubusercontent.com/ZHB/switzerland-geojson/05cc91014860ddd8a6c1704f4a421f1e9b1f0080/lakes/lake-thun.geojson",
    "https://raw.githubusercontent.com/ZHB/switzerland-geojson/05cc91014860ddd8a6c1704f4a421f1e9b1f0080/lakes/lake-wagitalersee.geojson",
    "https://raw.githubusercontent.com/ZHB/switzerland-geojson/05cc91014860ddd8a6c1704f4a421f1e9b1f0080/lakes/lake-walensee.geojson",
    "https://raw.githubusercontent.com/ZHB/switzerland-geojson/05cc91014860ddd8a6c1704f4a421f1e9b1f0080/lakes/lake-zurich.geojson",
];

fn parse_geojson_file(path: &str) -> RResult<MultiPolygon> {
    let file = File::open(path)?;
    let reader = BufReader::new(file);

    // Parse the GeoJSON file
    let geojson: GeoJson = serde_json::from_reader(reader)?;

    let polygons = FeatureCollection::try_from(geojson)?
        .into_iter()
        .filter_map(|feature| {
            feature.geometry.and_then(|geometry| {
                if let geojson::GeometryValue::Polygon {
                    coordinates: exteriors,
                } = geometry.value
                {
                    let polygons: MultiPolygon = exteriors
                        .into_iter()
                        .map(|exterior| {
                            Polygon::new(
                                exterior
                                    .into_iter()
                                    // The coordinates are inverted. It's normal
                                    .map(|coords| (coords[1], coords[0]))
                                    .collect(),
                                vec![],
                            )
                        })
                        .collect();
                    Some(polygons)
                } else {
                    None
                }
            })
        })
        .fold(MultiPolygon::new(vec![]), |res, p| res.union(&p));
    Ok(polygons)
}

pub struct ExcludedPolygons;

impl ExcludedPolygons {
    fn build_cache(multis: &MultiPolygon, path: &str) -> RResult<()> {
        let bytes = postcard::to_stdvec(multis)?;
        std::fs::write(path, bytes)?;
        Ok(())
    }

    fn load_from_cache(path: &str) -> RResult<MultiPolygon> {
        let data = std::fs::read(path)?;
        let multis: MultiPolygon = postcard::from_bytes(&data)?;
        Ok(multis)
    }

    pub async fn try_new(
        urls: &[&str],
        force_rebuild_cache: bool,
        cache_prefix: Option<String>,
    ) -> RResult<MultiPolygon> {
        let cache_path = format!(
            "{}/{}.cache",
            cache_prefix.unwrap_or("./".to_string()),
            hex::encode(Sha256::digest(
                urls.iter()
                    .fold(String::new(), |res, &s| res + s)
                    .as_bytes(),
            ))
        )
        .replace("//", "/");

        let multis = if !force_rebuild_cache && Path::new(&cache_path).exists() {
            Self::load_from_cache(&cache_path)?
        } else {
            let mut multis = Vec::new();
            for &url in urls {
                let unique_filename = hex::encode(Sha256::digest(url.as_bytes()));

                // The cache must be built.
                // If cache loading has failed, the cache must be rebuilt.
                let data_path = if Url::parse(url).is_ok() {
                    let data_path = env::temp_dir()
                        .join(&unique_filename)
                        .to_string_lossy()
                        .to_string();

                    if !Path::new(&data_path).exists() {
                        // The data must be downloaded.
                        log::info!("Downloading GeoJson data to {data_path}...");
                        let response = reqwest::get(url).await?;
                        let mut file = std::fs::File::create(&data_path)?;
                        let mut content = Cursor::new(response.bytes().await?);
                        std::io::copy(&mut content, &mut file)?;
                    }

                    data_path
                } else {
                    url.to_string()
                };

                log::info!("Parsing ExcludedPolygons data from {data_path}...");
                let local = parse_geojson_file(&data_path)?;

                multis.push(local);
            }

            let multis = multis
                .into_iter()
                .fold(MultiPolygon::new(vec![]), |poly, p| poly.union(&p));
            Self::build_cache(&multis, &cache_path)?;
            multis
        };

        Ok(multis)
    }
}

#[cfg(feature = "hectare")]
#[derive(Debug, Serialize, Deserialize)]
pub struct HectareData {
    data: Vec<HectareRecord>,
}

#[cfg(feature = "hectare")]
impl PartialEq for HectareData {
    fn eq(&self, other: &Self) -> bool {
        self.data
            .iter()
            .zip(other.data.iter())
            .all(|(lhs, rhs)| lhs.eq(rhs))
    }
}

#[cfg(feature = "hectare")]
impl HectareData {
    /// Loads and parses the data.
    /// If an URL is provided, the data containing the population per hectare is loaded from the specified URL which is downloaded automatically.
    /// If a path is provided, it must absolutely point to an valid archive (ZIP file).
    /// The ZIP archive is automatically decompressed into the temp_dir of the OS folder.
    pub async fn new(
        url_or_path: &str,
        force_rebuild_cache: bool,
        cache_prefix: Option<String>,
    ) -> RResult<Self> {
        let unique_filename = hex::encode(Sha256::digest(url_or_path.as_bytes()));
        let cache_path = format!(
            "{}/{unique_filename}.cache",
            cache_prefix.unwrap_or(String::from("./"))
        )
        .replace("//", "/");

        let hectare = if Path::new(&cache_path).exists() && !force_rebuild_cache {
            // Loading from cache.
            log::info!("Loading Hectare data from cache ({cache_path})...");

            // If loading from cache fails, None is returned.
            HectareData::load_from_cache(&cache_path).ok()
        } else {
            // No loading from cache.
            None
        };

        let hectare = if let Some(hectare) = hectare {
            // The cache has been loaded without error.
            hectare
        } else {
            // The cache must be built.
            // If cache loading has failed, the cache must be rebuilt.
            let compressed_data_path = if Url::parse(url_or_path).is_ok() {
                let compressed_data_path = env::temp_dir()
                    .join(format!("{unique_filename}.zip"))
                    .into_os_string()
                    .into_string()
                    .expect("Could not convert to string.");

                if !Path::new(&compressed_data_path).exists() {
                    // The data must be downloaded.
                    log::info!("Downloading HECTARE data to {compressed_data_path}...");
                    let response = reqwest::get(url_or_path).await?;
                    let mut file = std::fs::File::create(&compressed_data_path)?;
                    let mut content = Cursor::new(response.bytes().await?);
                    std::io::copy(&mut content, &mut file)?;
                }

                compressed_data_path
            } else {
                url_or_path.to_string()
            };

            let decompressed_data_path = env::temp_dir()
                .join(unique_filename)
                .into_os_string()
                .into_string()
                .expect("Could not convert to string.");

            if !Path::new(&decompressed_data_path).exists() {
                // The data must be decompressed.
                log::info!("Unzipping HECTARE archive into {decompressed_data_path}...");
                let file = File::open(&compressed_data_path)?;
                let mut archive = ZipArchive::new(BufReader::new(file))?;
                archive.extract(&decompressed_data_path)?;
            }

            log::info!("Parsing HECTARE data from {decompressed_data_path}...");

            let hectare = Self {
                data: Self::parse(&decompressed_data_path)?,
            };

            log::info!("Building cache...");
            hectare.build_cache(&cache_path)?;
            hectare
        };

        Ok(hectare)
    }

    fn parse(decompressed_data_path: &str) -> RResult<Vec<HectareRecord>> {
        let path = format!("{decompressed_data_path}/ag-b-00.03-vz2023statpop/STATPOP2023.csv");
        let file = File::open(path)?;

        let mut rdr = csv::ReaderBuilder::new().delimiter(b';').from_reader(file);
        rdr.records()
            .map(|result| {
                let record = result?;

                let reli: u64 = record[2].parse()?;
                let easting: f64 = record[3].parse()?;
                let northing: f64 = record[4].parse()?;
                let population: u64 = record[5].parse()?;

                let (latitude, longitude) = lv95_to_wgs84(easting, northing);
                // println!("{latitude}, {longitude}");
                Ok(HectareRecord {
                    reli,
                    longitude,
                    latitude,
                    population,
                    area: None,
                })
            })
            .collect()
    }

    pub fn data(self) -> Vec<HectareRecord> {
        self.data
    }

    fn build_cache(&self, path: &str) -> RResult<()> {
        let bytes = postcard::to_stdvec(self)?;
        fs::write(path, bytes)?;
        Ok(())
    }

    fn load_from_cache(path: &str) -> RResult<Self> {
        let data = fs::read(path)?;
        let hectare: HectareData = postcard::from_bytes(&data)?;
        Ok(hectare)
    }
}

#[cfg(feature = "hectare")]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HectareRecord {
    pub reli: u64,
    pub longitude: f64,
    pub latitude: f64,
    pub population: u64,
    pub area: Option<f64>,
}

#[cfg(feature = "hectare")]
#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct HectareJobsRecord {
    pub reli: u64,
    pub longitude: f64,
    pub latitude: f64,
    pub jobs: u64,
    pub area: Option<f64>,
}

#[cfg(feature = "hectare")]
pub async fn load_hectare_jobs(
    url_or_path: &str,
    force_rebuild_cache: bool,
    cache_prefix: Option<String>,
) -> RResult<Vec<HectareJobsRecord>> {
    use std::io::{Seek, Write};

    let cache_dir = Path::new(cache_prefix.as_deref().unwrap_or("."));
    let unique_filename = hex::encode(Sha256::digest(url_or_path.as_bytes()));
    let cache_path = cache_dir.join(format!("hectare_jobs_{unique_filename}.cache"));
    if !force_rebuild_cache
        && let Ok(bytes) = fs::read(&cache_path)
        && let Ok(records) = postcard::from_bytes(&bytes)
    {
        log::info!(
            "Loading Hectare jobs from cache ({})...",
            cache_path.display()
        );
        return Ok(records);
    }

    let file = if Url::parse(url_or_path).is_ok() {
        log::info!("Downloading Hectare jobs from {url_or_path}...");
        let mut response = reqwest::get(url_or_path).await?.error_for_status()?;
        let mut file = tempfile::tempfile()?;
        while let Some(chunk) = response.chunk().await? {
            file.write_all(&chunk)?;
        }
        file.rewind()?;
        file
    } else {
        File::open(url_or_path)?
    };

    log::info!("Parsing Hectare jobs from {url_or_path}...");
    let records = parse_hectare_jobs(file)?;
    let mut cache = tempfile::NamedTempFile::new_in(cache_dir)?;
    cache.write_all(&postcard::to_stdvec(&records)?)?;
    cache.persist(cache_path).map_err(|err| err.error)?;
    Ok(records)
}

#[cfg(feature = "hectare")]
fn parse_hectare_jobs(file: File) -> RResult<Vec<HectareJobsRecord>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "UPPERCASE")]
    struct Row {
        reli: u64,
        e_koord: f64,
        n_koord: f64,
        b08empt: u64,
    }

    let mut reader = csv::ReaderBuilder::new().delimiter(b';').from_reader(file);
    reader
        .deserialize::<Row>()
        .map(|row| {
            let row = row?;
            let (latitude, longitude) = lv95_to_wgs84(row.e_koord, row.n_koord);
            Ok(HectareJobsRecord {
                reli: row.reli,
                longitude,
                latitude,
                jobs: row.b08empt,
                area: None,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo::{LineString, Polygon};
    use std::fs;

    #[cfg(feature = "hectare")]
    #[tokio::test]
    async fn test_hectare_jobs_cache() -> RResult<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("jobs.csv");
        let header = "RELI;N_KOORD;E_KOORD;B08T;B08EMPT";
        fs::write(&path, format!("{header}\n48631117;1111700;2486300;4;12\n"))?;
        let cache_prefix = Some(dir.path().to_str().unwrap().to_owned());
        let path = path.to_str().unwrap();
        let records = load_hectare_jobs(path, false, cache_prefix.clone()).await?;
        let (latitude, longitude) = lv95_to_wgs84(2486300.0, 1111700.0);
        assert_eq!(
            serde_json::to_value(&records)?,
            serde_json::json!([{
                "reli": 48631117, "latitude": latitude, "longitude": longitude, "jobs": 12, "area": null
            }])
        );

        fs::write(path, format!("{header}\n48631117;1111700;2486300;4;4\n"))?;
        assert_eq!(
            load_hectare_jobs(path, false, cache_prefix.clone()).await?,
            records
        );
        assert_eq!(
            load_hectare_jobs(path, true, cache_prefix).await?[0].jobs,
            4
        );
        Ok(())
    }

    #[test]
    fn test_excluded_polygons_cache() {
        // Create a test MultiPolygon
        let exterior = vec![
            (0.0, 0.0),
            (10.0, 0.0),
            (10.0, 10.0),
            (0.0, 10.0),
            (0.0, 0.0),
        ];
        let polygon = Polygon::new(LineString::from(exterior), vec![]);
        let multi_polygon = MultiPolygon::new(vec![polygon]);

        let cache_path = env::temp_dir().join("test_excluded_polygons.cache");
        let cache_path = cache_path.to_str().unwrap();
        let _ = fs::remove_file(cache_path);
        ExcludedPolygons::build_cache(&multi_polygon, cache_path)
            .unwrap_or_else(|_| panic!("Failed to build cache {cache_path}"));

        assert!(
            std::path::Path::new(cache_path).exists(),
            "Cache file should exist"
        );

        let loaded_polygon = ExcludedPolygons::load_from_cache(cache_path)
            .unwrap_or_else(|_| panic!("Failed to load from {cache_path}"));

        assert_eq!(
            multi_polygon.0.len(),
            loaded_polygon.0.len(),
            "Number of polygons should match"
        );

        fs::remove_file(cache_path)
            .unwrap_or_else(|_| panic!("Failed to remove cache file {cache_path}"));
    }

    #[test]
    #[cfg(feature = "hectare")]
    fn test_hectare_data_cache() {
        let test_records = vec![
            HectareRecord {
                reli: 1,
                longitude: 6.14,
                latitude: 46.21,
                population: 1000,
                area: Some(100.0),
            },
            HectareRecord {
                reli: 2,
                longitude: 7.44,
                latitude: 46.95,
                population: 2000,
                area: Some(150.0),
            },
        ];

        let hectare_data = HectareData {
            data: test_records.clone(),
        };
        let cache_path = env::temp_dir().join("test_hectare.cache");
        let cache_path = cache_path.to_str().unwrap();
        let _ = fs::remove_file(cache_path);
        hectare_data
            .build_cache(cache_path)
            .unwrap_or_else(|_| panic!("Failed to build cache {cache_path}"));

        assert!(
            std::path::Path::new(cache_path).exists(),
            "Cache file should exist"
        );

        let loaded_data = HectareData::load_from_cache(cache_path)
            .unwrap_or_else(|_| panic!("Failed to load from {cache_path}"));
        assert_eq!(
            hectare_data.data.len(),
            loaded_data.data.len(),
            "Number of records should match"
        );

        for (original, loaded) in hectare_data.data.iter().zip(loaded_data.data.iter()) {
            assert_eq!(original.reli, loaded.reli);
            assert_eq!(original.longitude, loaded.longitude);
            assert_eq!(original.latitude, loaded.latitude);
            assert_eq!(original.population, loaded.population);
            assert_eq!(original.area, loaded.area);
        }
        fs::remove_file(cache_path)
            .unwrap_or_else(|_| panic!("Failed to remove cache file {cache_path}"));
    }
}
