use chrono::Duration;
use geo::{BoundingRect, Contains, Intersects, MultiPolygon, Point, Polygon, Rect, coord};
use hrdf_parser::Coordinates;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};

use crate::{
    RResult,
    isochrone::{
        constants::WALKING_SPEED_IN_KILOMETERS_PER_HOUR,
        utils::{time_to_distance, wgs84_to_lv95},
    },
};

/// Side in meters of the cells the coverage area is made of: those of the contour grid, so that
/// the edge of the area follows the walks around the stops instead of showing as steps.
const CELL_M: f64 = 100.0;

/// Cells per side of the blocks (1 km) the area is stored in, one bit per cell.
const BLOCK_CELLS: i32 = 10;

/// A block with all its cells.
const FULL_BLOCK: u128 = (1 << (BLOCK_CELLS * BLOCK_CELLS)) - 1;

/// Side in meters of the tiles used to find the Geofabrik extracts the area touches.
const EXTRACT_TILE_M: f64 = 10_000.0;

/// Extra distance in meters kept around every walk, so that stops and the area fill near its
/// edge still find the network (stops are snapped up to 300 m away). With it, the area is about
/// as large as with the 1 km cells used before, which measured best against a network reaching
/// farther (2026-12).
const MARGIN_M: f64 = 937.0;

/// Geofabrik's index of its extracts, with their boundaries.
pub const GEOFABRIK_INDEX_URL: &str = "https://download.geofabrik.de/index-v1.json";

/// Extracts of Europe that group several countries or regions, which other extracts already cover.
/// `great-britain` has no sub-regions in the index but overlaps those of `united-kingdom`.
const GROUPING_EXTRACTS: [&str; 4] = ["alps", "britain-and-ireland", "dach", "great-britain"];

fn is_grouping(id: &str) -> bool {
    GROUPING_EXTRACTS.contains(&id)
}

/// How far one can walk within `time_limit` after travelling for `elapsed`, or `None` if no
/// time is left.
pub fn walk_radius_m(time_limit: Duration, elapsed: Duration) -> Option<f64> {
    let remaining = time_limit - elapsed;
    (remaining > Duration::zero())
        .then(|| time_to_distance(remaining, WALKING_SPEED_IN_KILOMETERS_PER_HOUR))
}

/// An area made of cells of [`CELL_M`]: where foot ways are read from the neighboring extracts
/// (the walks around the stops), and where the walking network has all foot ways.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct CoverageArea {
    /// The blocks of [`BLOCK_CELLS`] x [`BLOCK_CELLS`] cells with any cell in the area, with
    /// one bit per cell (bit `BLOCK_CELLS * row + column`).
    blocks: FxHashMap<(i32, i32), u128>,
}

fn cell_of(easting: f64, northing: f64) -> (i32, i32) {
    (
        (easting / CELL_M).floor() as i32,
        (northing / CELL_M).floor() as i32,
    )
}

fn block_and_bit((x, y): (i32, i32)) -> ((i32, i32), u32) {
    let block = (x.div_euclid(BLOCK_CELLS), y.div_euclid(BLOCK_CELLS));
    let bit = y.rem_euclid(BLOCK_CELLS) * BLOCK_CELLS + x.rem_euclid(BLOCK_CELLS);
    (block, bit as u32)
}

impl CoverageArea {
    /// The cells whose center is within a walk of the given radius (in meters) around a stop,
    /// plus [`MARGIN_M`] and half the diagonal of a cell.
    pub fn around(walks: impl IntoIterator<Item = (Coordinates, f64)>) -> Self {
        let half_diagonal = CELL_M * std::f64::consts::FRAC_1_SQRT_2;
        let mut area = Self::default();
        for (stop, radius) in walks {
            let reach = radius + MARGIN_M + half_diagonal;
            let (e, n) = (stop.easting().unwrap(), stop.northing().unwrap());
            let (_, cn) = cell_of(e, n);
            let k = (reach / CELL_M).ceil() as i32;
            for y in cn - k..=cn + k {
                let dy = (y as f64 + 0.5) * CELL_M - n;
                if dy.abs() > reach {
                    continue;
                }
                // The cells of this row whose center is within reach.
                let half_width = (reach * reach - dy * dy).sqrt();
                let first = ((e - half_width) / CELL_M - 0.5).ceil() as i32;
                let last = ((e + half_width) / CELL_M - 0.5).floor() as i32;
                area.insert_row(y, first, last);
            }
        }
        area
    }

    /// The cells inside a (LV95) polygon: its blocks entirely inside, and in the blocks across
    /// its boundary, the cells whose center is inside (at most half a cell of those is outside).
    pub fn from_polygon(polygon: &MultiPolygon) -> Self {
        let mut area = Self::default();
        let Some(bounds) = polygon.bounding_rect() else {
            return area;
        };
        let block_m = CELL_M * BLOCK_CELLS as f64;
        let block_of = |v: f64| (v / block_m).floor() as i32;
        for bx in block_of(bounds.min().x)..=block_of(bounds.max().x) {
            for by in block_of(bounds.min().y)..=block_of(bounds.max().y) {
                let rect = Rect::new(
                    coord! { x: bx as f64 * block_m, y: by as f64 * block_m },
                    coord! { x: (bx + 1) as f64 * block_m, y: (by + 1) as f64 * block_m },
                );
                if polygon.contains(&rect.to_polygon()) {
                    area.blocks.insert((bx, by), FULL_BLOCK);
                } else if polygon.intersects(&rect) {
                    for x in bx * BLOCK_CELLS..(bx + 1) * BLOCK_CELLS {
                        for y in by * BLOCK_CELLS..(by + 1) * BLOCK_CELLS {
                            let center =
                                Point::new((x as f64 + 0.5) * CELL_M, (y as f64 + 0.5) * CELL_M);
                            if polygon.contains(&center) {
                                area.insert_row(y, x, x);
                            }
                        }
                    }
                }
            }
        }
        area
    }

    pub fn extend(&mut self, other: &CoverageArea) {
        for (&block, &bits) in &other.blocks {
            *self.blocks.entry(block).or_default() |= bits;
        }
    }

    /// Adds the cells `first..=last` of row `y`.
    fn insert_row(&mut self, y: i32, first: i32, last: i32) {
        if first > last {
            return;
        }
        let row = y.rem_euclid(BLOCK_CELLS);
        for bx in first.div_euclid(BLOCK_CELLS)..=last.div_euclid(BLOCK_CELLS) {
            let low = first.max(bx * BLOCK_CELLS) - bx * BLOCK_CELLS;
            let high = last.min(bx * BLOCK_CELLS + BLOCK_CELLS - 1) - bx * BLOCK_CELLS;
            let bits = ((1u128 << (high - low + 1)) - 1) << (row * BLOCK_CELLS + low);
            *self
                .blocks
                .entry((bx, y.div_euclid(BLOCK_CELLS)))
                .or_default() |= bits;
        }
    }

    fn has_cell(&self, cell: (i32, i32)) -> bool {
        let (block, bit) = block_and_bit(cell);
        self.blocks
            .get(&block)
            .is_some_and(|bits| (bits >> bit) & 1 == 1)
    }

    pub fn contains(&self, coordinates: Coordinates) -> bool {
        self.has_cell(cell_of(
            coordinates.easting().unwrap(),
            coordinates.northing().unwrap(),
        ))
    }

    /// Whether a point is outside the area, or in one of its cells next to a cell outside it:
    /// where a walk along the network can leave the area.
    pub fn is_at_edge(&self, coordinates: Coordinates) -> bool {
        let (x, y) = cell_of(
            coordinates.easting().unwrap(),
            coordinates.northing().unwrap(),
        );
        (-1..=1).any(|i| (-1..=1).any(|j| !self.has_cell((x + i, y + j))))
    }

    pub fn area_km2(&self) -> f64 {
        let cells: u32 = self.blocks.values().map(|bits| bits.count_ones()).sum();
        cells as f64 * CELL_M * CELL_M / 1e6
    }

    /// Whether the area touches a (LV95) polygon. Checked by tiles of [`EXTRACT_TILE_M`], so it
    /// may answer yes for a polygon up to one tile away.
    fn intersects(&self, tiles: &FxHashSet<(i32, i32)>, polygon: &MultiPolygon) -> bool {
        tiles.iter().any(|&(tx, ty)| {
            let rect = Rect::new(
                coord! { x: tx as f64 * EXTRACT_TILE_M, y: ty as f64 * EXTRACT_TILE_M },
                coord! { x: (tx + 1) as f64 * EXTRACT_TILE_M, y: (ty + 1) as f64 * EXTRACT_TILE_M },
            );
            polygon.intersects(&rect)
        })
    }

    fn tiles(&self) -> FxHashSet<(i32, i32)> {
        let blocks_per_tile = (EXTRACT_TILE_M / (CELL_M * BLOCK_CELLS as f64)) as i32;
        self.blocks
            .keys()
            .map(|&(bx, by)| {
                (
                    bx.div_euclid(blocks_per_tile),
                    by.div_euclid(blocks_per_tile),
                )
            })
            .collect()
    }

    /// The PBF URLs of the Geofabrik extracts the area touches (besides Switzerland, which is
    /// read in full). Only the smallest extracts of Europe are used, so that as little as
    /// possible is downloaded.
    pub fn geofabrik_extracts(&self, index_json: &str) -> RResult<Vec<String>> {
        let index: GeofabrikIndex = serde_json::from_str(index_json)?;
        let parents: rustc_hash::FxHashMap<&str, Option<&str>> = index
            .features
            .iter()
            .map(|f| (f.properties.id.as_str(), f.properties.parent.as_deref()))
            .collect();
        let has_children: FxHashSet<&str> = parents.values().flatten().copied().collect();
        let is_in_europe = |id: &str| {
            let mut parent = parents.get(id).copied().flatten();
            while let Some(id) = parent {
                if is_grouping(id) {
                    return false;
                }
                if id == "europe" {
                    return true;
                }
                parent = parents.get(id).copied().flatten();
            }
            false
        };

        let tiles = self.tiles();
        let mut urls = Vec::new();
        for feature in &index.features {
            let id = feature.properties.id.as_str();
            if id == "switzerland"
                || is_grouping(id)
                || has_children.contains(id)
                || !is_in_europe(id)
            {
                continue;
            }
            if self.intersects(&tiles, &feature.geometry.to_lv95()) {
                urls.push(feature.properties.urls.pbf.clone());
            }
        }
        urls.sort();
        Ok(urls)
    }
}

/// The (LV95) boundary of the Geofabrik extract with this PBF URL, if it is one. Geofabrik serves
/// some extracts under several URLs (`europe/switzerland-latest.osm.pbf` and
/// `europe/switzerland/switzerland-latest.osm.pbf`), so they are matched by file name, which is
/// unique.
pub fn geofabrik_extract_boundary(
    index_json: &str,
    pbf_url: &str,
) -> RResult<Option<MultiPolygon>> {
    let Some(name) = geofabrik_file_name(pbf_url) else {
        return Ok(None);
    };
    extract_boundary_where(index_json, |urls| {
        geofabrik_file_name(&urls.pbf) == Some(name)
    })
}

/// The (LV95) boundary of the Geofabrik extract whose updates are at `updates_url`, as the
/// header of its files says, if it is one.
pub fn geofabrik_extract_boundary_of_updates(
    index_json: &str,
    updates_url: &str,
) -> RResult<Option<MultiPolygon>> {
    extract_boundary_where(index_json, |urls| {
        urls.updates.as_deref() == Some(updates_url)
    })
}

fn extract_boundary_where(
    index_json: &str,
    matches: impl Fn(&GeofabrikUrls) -> bool,
) -> RResult<Option<MultiPolygon>> {
    let index: GeofabrikIndex = serde_json::from_str(index_json)?;
    Ok(index
        .features
        .iter()
        .find(|f| matches(&f.properties.urls))
        .map(|f| f.geometry.to_lv95()))
}

/// Whether this PBF URL or path is a Geofabrik download, whose extract boundary is in the index.
pub fn is_geofabrik_url(pbf_url_or_path: &str) -> bool {
    geofabrik_file_name(pbf_url_or_path).is_some()
}

fn geofabrik_file_name(url: &str) -> Option<&str> {
    url.strip_prefix("https://download.geofabrik.de/")?
        .rsplit('/')
        .next()
}

#[derive(Debug, Deserialize)]
struct GeofabrikIndex {
    features: Vec<GeofabrikFeature>,
}

#[derive(Debug, Deserialize)]
struct GeofabrikFeature {
    properties: GeofabrikProperties,
    geometry: GeofabrikGeometry,
}

#[derive(Debug, Deserialize)]
struct GeofabrikProperties {
    id: String,
    parent: Option<String>,
    urls: GeofabrikUrls,
}

#[derive(Debug, Deserialize)]
struct GeofabrikUrls {
    pbf: String,
    updates: Option<String>,
}

/// A GeoJSON MultiPolygon in (longitude, latitude).
#[derive(Debug, Deserialize)]
struct GeofabrikGeometry {
    coordinates: Vec<Vec<Vec<[f64; 2]>>>,
}

impl GeofabrikGeometry {
    fn to_lv95(&self) -> MultiPolygon {
        let ring = |ring: &Vec<[f64; 2]>| {
            ring.iter()
                .map(|&[longitude, latitude]| wgs84_to_lv95(latitude, longitude))
                .collect::<Vec<_>>()
                .into()
        };
        self.coordinates
            .iter()
            .filter(|rings| !rings.is_empty())
            .map(|rings| Polygon::new(ring(&rings[0]), rings[1..].iter().map(ring).collect()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hrdf_parser::CoordinateSystem;

    fn at(easting: f64, northing: f64) -> Coordinates {
        Coordinates::new(CoordinateSystem::LV95, easting, northing)
    }

    #[test]
    fn the_walk_around_a_stop_shrinks_with_the_time_it_takes_to_get_there() {
        let hour = Duration::minutes(60);
        // 60 min at 4 km/h.
        assert!((walk_radius_m(hour, Duration::zero()).unwrap() - 4000.0).abs() < 1.0);
        // A 30 min ride leaves 30 min to walk.
        assert!((walk_radius_m(hour, Duration::minutes(30)).unwrap() - 2000.0).abs() < 1.0);
        // A ride of the whole hour, or longer, leaves nothing.
        assert_eq!(walk_radius_m(hour, hour), None);
        assert_eq!(walk_radius_m(hour, Duration::minutes(70)), None);
    }

    #[test]
    fn cells_within_the_walk_around_a_stop_are_covered() {
        // 1 km plus the margin (937 m) and half a cell diagonal (71 m): 2,008 m.
        let area = CoverageArea::around([(at(2_600_550.0, 1_200_550.0), 1000.0)]);
        assert!(area.contains(at(2_600_550.0, 1_200_550.0)));
        assert!(area.contains(at(2_602_450.0, 1_200_550.0)));
        assert!(area.contains(at(2_599_250.0, 1_199_250.0)));
        assert!(!area.contains(at(2_602_650.0, 1_200_550.0)));
        assert!(!area.contains(at(2_602_050.0, 1_202_050.0)));
        // About the disk's area.
        let disk_km2 = std::f64::consts::PI * 2.008f64.powi(2);
        assert!(
            (area.area_km2() - disk_km2).abs() < 0.1,
            "{}",
            area.area_km2()
        );
    }

    #[test]
    fn rows_of_cells_cross_blocks_and_negative_coordinates() {
        let mut area = CoverageArea::default();
        // Cells -15..=12 of row -3: blocks -2, -1, 0 and 1.
        area.insert_row(-3, -15, 12);
        assert_eq!(area.area_km2(), 28.0 * 0.01);
        assert!(area.contains(at(-1450.0, -250.0)));
        assert!(area.contains(at(1250.0, -250.0)));
        assert!(!area.contains(at(-1550.0, -250.0)));
        assert!(!area.contains(at(1350.0, -250.0)));
        assert!(!area.contains(at(0.0, -350.0)));
        assert!(!area.contains(at(0.0, -150.0)));
    }

    #[test]
    fn the_edge_is_the_outside_and_the_cells_next_to_it() {
        // 5 x 5 cells of 100 m: the inner 3 x 3 have covered cells all around them, the outer
        // ring does not.
        let mut area = CoverageArea::default();
        for y in 0..5 {
            area.insert_row(y, 0, 4);
        }
        assert!(!area.is_at_edge(at(250.0, 250.0)));
        assert!(!area.is_at_edge(at(150.0, 350.0)));
        assert!(area.is_at_edge(at(50.0, 250.0)));
        assert!(area.is_at_edge(at(450.0, 450.0)));
        assert!(area.is_at_edge(at(550.0, 250.0)));
    }

    #[test]
    fn polygons_cover_the_cells_whose_center_is_inside() {
        let rectangle: MultiPolygon = vec![Polygon::new(
            vec![
                (0.0, 0.0),
                (2520.0, 0.0),
                (2520.0, 1480.0),
                (0.0, 1480.0),
                (0.0, 0.0),
            ]
            .into(),
            vec![],
        )]
        .into();
        // The blocks (0, 0) and (1, 0) are entirely inside, the rest by cells: 25 x 15 cells.
        let area = CoverageArea::from_polygon(&rectangle);
        assert!((area.area_km2() - 3.75).abs() < 1e-9, "{}", area.area_km2());
        assert!(area.contains(at(1900.0, 900.0)));
        assert!(area.contains(at(2490.0, 1390.0)));
        assert!(!area.contains(at(2510.0, 500.0)));
        assert!(!area.contains(at(500.0, 1510.0)));
    }

    #[test]
    fn areas_are_merged_cell_by_cell() {
        let mut area = CoverageArea::default();
        area.insert_row(0, 0, 9);
        let mut other = CoverageArea::default();
        other.insert_row(0, 5, 14);
        other.insert_row(-1, 0, 0);
        area.extend(&other);
        assert!((area.area_km2() - 0.16).abs() < 1e-9);
        assert!(area.contains(at(1450.0, 50.0)));
        assert!(area.contains(at(50.0, -50.0)));
        assert!(!area.contains(at(150.0, -50.0)));
    }

    #[test]
    fn extracts_are_found_by_file_name_whatever_their_url() {
        let index = r#"{"features":[{"properties":{"id":"switzerland","parent":"europe","urls":{"pbf":"https://download.geofabrik.de/europe/switzerland/switzerland-latest.osm.pbf"}},"geometry":{"type":"MultiPolygon","coordinates":[[[[7.0,46.0],[8.0,46.0],[8.0,47.0],[7.0,46.0]]]]}}]}"#;
        for url in [
            "https://download.geofabrik.de/europe/switzerland-latest.osm.pbf",
            "https://download.geofabrik.de/europe/switzerland/switzerland-latest.osm.pbf",
        ] {
            assert!(
                geofabrik_extract_boundary(index, url).unwrap().is_some(),
                "{url}"
            );
        }
        assert!(
            geofabrik_extract_boundary(index, "https://example.com/switzerland-latest.osm.pbf")
                .unwrap()
                .is_none()
        );
        assert!(
            geofabrik_extract_boundary(index, "/data/switzerland.osm.pbf")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn extracts_are_found_by_the_updates_their_files_name() {
        let index = r#"{"features":[{"properties":{"id":"switzerland","parent":"europe","urls":{"pbf":"https://download.geofabrik.de/europe/switzerland/switzerland-latest.osm.pbf","updates":"https://download.geofabrik.de/europe/switzerland/updates"}},"geometry":{"type":"MultiPolygon","coordinates":[[[[7.0,46.0],[8.0,46.0],[8.0,47.0],[7.0,46.0]]]]}}]}"#;
        let of = |url| geofabrik_extract_boundary_of_updates(index, url).unwrap();
        assert!(of("https://download.geofabrik.de/europe/switzerland/updates").is_some());
        assert!(of("https://download.geofabrik.de/europe/austria/updates").is_none());
    }

    #[test]
    fn only_the_smallest_european_extracts_touching_the_area_are_used() {
        let square = |west: f64, south: f64, east: f64, north: f64| {
            format!(
                "[[[[{west},{south}],[{east},{south}],[{east},{north}],[{west},{north}],[{west},{south}]]]]"
            )
        };
        let feature = |id: &str, parent: Option<&str>, geometry: String| {
            let parent = parent.map_or("null".to_string(), |p| format!("\"{p}\""));
            format!(
                r#"{{"properties":{{"id":"{id}","parent":{parent},"urls":{{"pbf":"https://x/{id}.osm.pbf"}}}},"geometry":{{"type":"MultiPolygon","coordinates":{geometry}}}}}"#
            )
        };
        // Around Basel (47.56, 7.59).
        let near = square(7.5, 47.5, 7.7, 47.7);
        let far = square(12.0, 52.0, 12.2, 52.2);
        let index = format!(
            r#"{{"features":[{}]}}"#,
            [
                feature("europe", None, near.clone()),
                feature("germany", Some("europe"), near.clone()),
                feature("baden-wuerttemberg", Some("germany"), near.clone()),
                feature("brandenburg", Some("germany"), far.clone()),
                feature("switzerland", Some("europe"), near.clone()),
                feature("alps", Some("europe"), near.clone()),
                feature("australia", None, near.clone()),
                feature("act", Some("australia"), near.clone()),
            ]
            .join(",")
        );
        let (e, n) = wgs84_to_lv95(47.56, 7.59);
        let area = CoverageArea::around([(at(e, n), 1000.0)]);
        assert_eq!(
            area.geofabrik_extracts(&index).unwrap(),
            ["https://x/baden-wuerttemberg.osm.pbf"]
        );
    }
}
