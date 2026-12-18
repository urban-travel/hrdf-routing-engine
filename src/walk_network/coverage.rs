use chrono::Duration;
use geo::{BoundingRect, Contains, Intersects, MultiPolygon, Polygon, Rect, coord};
use hrdf_parser::Coordinates;
use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};

use crate::{
    RResult,
    isochrone::{
        constants::WALKING_SPEED_IN_KILOMETERS_PER_HOUR,
        utils::{time_to_distance, wgs84_to_lv95},
    },
};

/// Side in meters of the cells the coverage area is made of.
const CELL_M: f64 = 1000.0;

/// Extra distance kept around every walk, so that stops and the area fill near its edge still
/// find the network (stops are snapped up to 300 m away).
const MARGIN_M: f64 = 300.0;

/// Cells per side of the blocks used to find the Geofabrik extracts the area touches.
const BLOCK_CELLS: i32 = 10;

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
    cells: FxHashSet<(i32, i32)>,
}

fn cell_of(easting: f64, northing: f64) -> (i32, i32) {
    (
        (easting / CELL_M).floor() as i32,
        (northing / CELL_M).floor() as i32,
    )
}

impl CoverageArea {
    /// The cells any of whose points is within a walk of the given radius (in meters) around a
    /// stop, plus [`MARGIN_M`].
    pub fn around(walks: impl IntoIterator<Item = (Coordinates, f64)>) -> Self {
        let half_diagonal = CELL_M * std::f64::consts::FRAC_1_SQRT_2;
        let mut cells = FxHashSet::default();
        for (stop, radius) in walks {
            let reach = radius + MARGIN_M + half_diagonal;
            let (e, n) = (stop.easting().unwrap(), stop.northing().unwrap());
            let (ce, cn) = cell_of(e, n);
            let k = (reach / CELL_M).ceil() as i32;
            for i in -k..=k {
                for j in -k..=k {
                    let x = (ce + i) as f64 * CELL_M + CELL_M / 2.0;
                    let y = (cn + j) as f64 * CELL_M + CELL_M / 2.0;
                    if (x - e).powi(2) + (y - n).powi(2) <= reach * reach {
                        cells.insert((ce + i, cn + j));
                    }
                }
            }
        }
        Self { cells }
    }

    /// The cells entirely inside a (LV95) polygon. A cell only partly inside is left out, since
    /// part of it has no data.
    pub fn from_polygon(polygon: &MultiPolygon) -> Self {
        let mut cells = FxHashSet::default();
        let Some(bounds) = polygon.bounding_rect() else {
            return Self { cells };
        };
        let (min_x, min_y) = cell_of(bounds.min().x, bounds.min().y);
        let (max_x, max_y) = cell_of(bounds.max().x, bounds.max().y);
        for x in min_x..=max_x {
            for y in min_y..=max_y {
                let rect = Rect::new(
                    coord! { x: x as f64 * CELL_M, y: y as f64 * CELL_M },
                    coord! { x: (x + 1) as f64 * CELL_M, y: (y + 1) as f64 * CELL_M },
                );
                if polygon.contains(&rect.to_polygon()) {
                    cells.insert((x, y));
                }
            }
        }
        Self { cells }
    }

    /// The cells containing any of the points.
    pub fn of_points(points: impl IntoIterator<Item = Coordinates>) -> Self {
        let cells = points
            .into_iter()
            .map(|point| cell_of(point.easting().unwrap(), point.northing().unwrap()))
            .collect();
        Self { cells }
    }

    pub fn extend(&mut self, other: &CoverageArea) {
        self.cells.extend(other.cells.iter().copied());
    }

    pub fn contains(&self, coordinates: Coordinates) -> bool {
        self.cells.contains(&cell_of(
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
        (-1..=1).any(|i| (-1..=1).any(|j| !self.cells.contains(&(x + i, y + j))))
    }

    /// How deep in meters a point is inside the area: its distance to the nearest cell outside
    /// it, if less than a cell (`None` deeper, and 0 outside the area).
    pub fn depth(&self, coordinates: Coordinates) -> Option<f64> {
        let (e, n) = (
            coordinates.easting().unwrap(),
            coordinates.northing().unwrap(),
        );
        let (x, y) = cell_of(e, n);
        // Cells farther than the 3 x 3 around the point's cell are at least a cell away.
        (-1..=1)
            .flat_map(|i| (-1..=1).map(move |j| (x + i, y + j)))
            .filter(|cell| !self.cells.contains(cell))
            .map(|(cx, cy)| {
                let (x0, y0) = (cx as f64 * CELL_M, cy as f64 * CELL_M);
                let dx = (x0 - e).max(e - (x0 + CELL_M)).max(0.0);
                let dy = (y0 - n).max(n - (y0 + CELL_M)).max(0.0);
                dx.hypot(dy)
            })
            .min_by(f64::total_cmp)
            .filter(|&depth| depth < CELL_M)
    }

    pub fn area_km2(&self) -> f64 {
        self.cells.len() as f64 * CELL_M * CELL_M / 1e6
    }

    /// Whether the area touches a (LV95) polygon. Checked by blocks of cells, so it may answer
    /// yes for a polygon up to one block away.
    fn intersects(&self, blocks: &FxHashSet<(i32, i32)>, polygon: &MultiPolygon) -> bool {
        let block_m = CELL_M * BLOCK_CELLS as f64;
        blocks.iter().any(|&(bx, by)| {
            let rect = Rect::new(
                coord! { x: bx as f64 * block_m, y: by as f64 * block_m },
                coord! { x: (bx + 1) as f64 * block_m, y: (by + 1) as f64 * block_m },
            );
            polygon.intersects(&rect)
        })
    }

    fn blocks(&self) -> FxHashSet<(i32, i32)> {
        self.cells
            .iter()
            .map(|&(x, y)| (x.div_euclid(BLOCK_CELLS), y.div_euclid(BLOCK_CELLS)))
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

        let blocks = self.blocks();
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
            if self.intersects(&blocks, &feature.geometry.to_lv95()) {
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
    let index: GeofabrikIndex = serde_json::from_str(index_json)?;
    Ok(index
        .features
        .iter()
        .find(|f| geofabrik_file_name(&f.properties.urls.pbf) == Some(name))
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
        let area = CoverageArea::around([(at(2_600_500.0, 1_200_500.0), 1000.0)]);
        assert!(area.contains(at(2_600_500.0, 1_200_500.0)));
        assert!(area.contains(at(2_601_700.0, 1_200_500.0)));
        assert!(!area.contains(at(2_603_500.0, 1_200_500.0)));
    }

    #[test]
    fn the_edge_is_the_outside_and_the_cells_next_to_it() {
        // 5 x 5 cells: the inner 3 x 3 have covered cells all around them, the outer ring does not.
        let area = CoverageArea::of_points((0..5).flat_map(|x| {
            (0..5).map(move |y| at(500.0 + 1000.0 * x as f64, 500.0 + 1000.0 * y as f64))
        }));
        assert!(!area.is_at_edge(at(2500.0, 2500.0)));
        assert!(!area.is_at_edge(at(1500.0, 3500.0)));
        assert!(area.is_at_edge(at(500.0, 2500.0)));
        assert!(area.is_at_edge(at(4500.0, 4500.0)));
        assert!(area.is_at_edge(at(5500.0, 2500.0)));
    }

    #[test]
    fn the_depth_is_the_distance_to_the_nearest_cell_outside() {
        // Cells (0, 0) and (1, 0) only.
        let area = CoverageArea::of_points([at(500.0, 500.0), at(1500.0, 500.0)]);
        assert_eq!(area.depth(at(2500.0, 500.0)), Some(0.0));
        assert_eq!(area.depth(at(1000.0, 300.0)), Some(300.0));
        assert_eq!(area.depth(at(1000.0, 500.0)), Some(500.0));
        // Inside a large area, a cell or more from its edge.
        let large = CoverageArea::of_points((0..5).flat_map(|x| {
            (0..5).map(move |y| at(500.0 + 1000.0 * x as f64, 500.0 + 1000.0 * y as f64))
        }));
        assert_eq!(large.depth(at(2500.0, 2500.0)), None);
        assert!((large.depth(at(200.0, 2500.0)).unwrap() - 200.0).abs() < 1e-9);
        assert_eq!(large.depth(at(1200.0, 2500.0)), None);
    }

    #[test]
    fn polygons_cover_the_cells_inside_them_and_points_their_own_cells() {
        let rectangle: MultiPolygon = vec![Polygon::new(
            vec![
                (0.0, 0.0),
                (2500.0, 0.0),
                (2500.0, 1500.0),
                (0.0, 1500.0),
                (0.0, 0.0),
            ]
            .into(),
            vec![],
        )]
        .into();
        // Only the cells (0, 0) and (1, 0) are entirely inside.
        let area = CoverageArea::from_polygon(&rectangle);
        assert_eq!(area.area_km2(), 2.0);
        assert!(area.contains(at(1900.0, 900.0)));
        assert!(!area.contains(at(2100.0, 500.0)));
        assert!(!area.contains(at(500.0, 1100.0)));

        let mut points = CoverageArea::of_points([at(500.0, 500.0), at(-500.0, -500.0)]);
        assert_eq!(points.area_km2(), 2.0);
        assert!(points.contains(at(-900.0, -100.0)));
        assert!(!points.contains(at(-500.0, 500.0)));
        points.extend(&area);
        assert_eq!(points.area_km2(), 3.0);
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
