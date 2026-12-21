use hrdf_parser::{CoordinateSystem, Coordinates};
use osmpbf::{BlobDecode, BlobReader, Element, ElementReader};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{RResult, isochrone::utils::wgs84_to_lv95};

/// What the header of an OSM PBF file says about the extract it comes from (Geofabrik's say it).
#[derive(Debug, Clone, PartialEq)]
pub struct ExtractHeader {
    /// Where the updates of the extract are, which names it.
    pub updates_url: String,
    /// When the data was taken, in seconds since 1970.
    pub timestamp: Option<i64>,
}

/// The extract header of an OSM PBF file, if its header (its first block) has one.
pub fn extract_header(path: &str) -> RResult<Option<ExtractHeader>> {
    let Some(blob) = BlobReader::from_path(path)?.next() else {
        return Ok(None);
    };
    let BlobDecode::OsmHeader(header) = blob?.decode()? else {
        return Ok(None);
    };
    Ok(header
        .osmosis_replication_base_url()
        .map(|updates_url| ExtractHeader {
            updates_url: updates_url.to_string(),
            timestamp: header.osmosis_replication_timestamp(),
        }))
}

/// Walking on steps is slower than on flat ground.
const STEPS_SPEED_FACTOR: f64 = 0.5;

/// `highway=*` values a pedestrian can walk on.
const WALKABLE_HIGHWAYS: [&str; 20] = [
    "footway",
    "pedestrian",
    "path",
    "steps",
    "living_street",
    "residential",
    "service",
    "unclassified",
    "road",
    "track",
    "cycleway",
    "bridleway",
    "corridor",
    "platform",
    "tertiary",
    "tertiary_link",
    "secondary",
    "secondary_link",
    "primary",
    "primary_link",
];

/// `railway=*` values describing an active rail line (as opposed to e.g. a platform or an
/// abandoned line turned into a path).
const RAIL_LINES: [&str; 9] = [
    "rail",
    "light_rail",
    "subway",
    "tram",
    "narrow_gauge",
    "funicular",
    "monorail",
    "miniature",
    "preserved",
];

/// A way of the OSM extract that can be walked on.
#[derive(Debug, Clone, PartialEq)]
pub struct FootWay {
    /// OSM node ids along the way.
    pub nodes: Vec<i64>,
    /// Walking speed on this way relative to the normal walking speed.
    pub speed_factor: f64,
}

/// Returns the relative walking speed on a way with the given tags, or `None` if the way must not
/// be part of the walking graph.
///
/// Only ways that a pedestrian can reasonably walk on are kept. Motorways, motor roads and every
/// other means of transport (ferries, aerialways, railways, escalators, ...) are left out, so the
/// graph contains walking edges only.
pub fn foot_speed_factor<'a>(tags: impl IntoIterator<Item = (&'a str, &'a str)>) -> Option<f64> {
    let mut highway = None;
    let mut foot = None;
    let mut access = None;
    let mut is_motorroad = false;
    let mut is_other_transport = false;

    for (key, value) in tags {
        match key {
            "highway" => highway = Some(value),
            "foot" => foot = Some(value),
            "access" => access = Some(value),
            "motorroad" => is_motorroad = value == "yes",
            "route" if value == "ferry" => is_other_transport = true,
            "railway" if RAIL_LINES.contains(&value) => is_other_transport = true,
            "aerialway" | "conveying" => is_other_transport = true,
            _ => {}
        }
    }

    // Motorways, motor roads (trunk) and anything that is not a walkable highway are excluded,
    // whatever the foot tag says.
    let highway = highway?;
    if is_motorroad || is_other_transport || !WALKABLE_HIGHWAYS.contains(&highway) {
        return None;
    }

    match foot {
        Some("no" | "private" | "use_sidepath") => return None,
        Some("yes" | "designated" | "permissive") => {}
        _ => {
            if matches!(access, Some("no" | "private")) {
                return None;
            }
        }
    }

    Some(if highway == "steps" {
        STEPS_SPEED_FACTOR
    } else {
        1.0
    })
}

/// Foot ways and the coordinates of their nodes, read from one or more OSM extracts.
#[derive(Debug, Default)]
pub struct OsmData {
    pub ways: Vec<FootWay>,
    /// LV95 coordinates of the nodes of `ways`. Nodes outside the extracts (or outside the area
    /// they were read in) are missing, which cuts the ways there.
    pub node_coordinates: FxHashMap<i64, Coordinates>,
    /// OSM ids of the ways read so far, so that ways in several (overlapping) extracts are only
    /// read once.
    way_ids: FxHashSet<i64>,
}

impl OsmData {
    /// Reads all foot ways of an extract.
    pub fn read(path: &str) -> RResult<Self> {
        let mut data = Self::default();
        data.add(path, |_| true)?;
        Ok(data)
    }

    /// Adds the foot ways of an extract, cut to the nodes for which `keep` is true, skipping
    /// the ways already read.
    pub fn add(&mut self, path: &str, keep: impl Fn(Coordinates) -> bool + Sync) -> RResult<()> {
        log::info!("Reading foot-accessible ways from {path}...");
        let way_ids = &self.way_ids;
        let ways = ElementReader::from_path(path)?.par_map_reduce(
            |element| match element {
                Element::Way(way) if !way_ids.contains(&way.id()) => foot_speed_factor(way.tags())
                    .map(|speed_factor| {
                        (
                            way.id(),
                            FootWay {
                                nodes: way.refs().collect(),
                                speed_factor,
                            },
                        )
                    })
                    .into_iter()
                    .collect(),
                _ => Vec::new(),
            },
            Vec::new,
            |mut lhs, rhs| {
                lhs.extend(rhs);
                lhs
            },
        )?;

        let needed: FxHashSet<i64> = ways
            .iter()
            .flat_map(|(_, w)| w.nodes.iter().copied())
            .filter(|id| !self.node_coordinates.contains_key(id))
            .collect();
        log::info!(
            "Found {} new foot-accessible ways with {} new nodes, reading node coordinates...",
            ways.len(),
            needed.len()
        );

        let nodes = ElementReader::from_path(path)?.par_map_reduce(
            |element| {
                let (id, latitude, longitude) = match element {
                    Element::Node(node) => (node.id(), node.lat(), node.lon()),
                    Element::DenseNode(node) => (node.id(), node.lat(), node.lon()),
                    _ => return Vec::new(),
                };
                if !needed.contains(&id) {
                    return Vec::new();
                }
                let (easting, northing) = wgs84_to_lv95(latitude, longitude);
                let coordinates = Coordinates::new(CoordinateSystem::LV95, easting, northing);
                if keep(coordinates) {
                    vec![(id, coordinates)]
                } else {
                    Vec::new()
                }
            },
            Vec::new,
            |mut lhs, rhs| {
                lhs.extend(rhs);
                lhs
            },
        )?;
        drop(needed);
        self.node_coordinates.extend(nodes);

        // Only keep the parts of the ways that have coordinates.
        let node_coordinates = &self.node_coordinates;
        for (id, way) in ways {
            self.way_ids.insert(id);
            for run in way
                .nodes
                .split(|id| !node_coordinates.contains_key(id))
                .filter(|run| run.len() >= 2)
            {
                self.ways.push(FootWay {
                    nodes: run.to_vec(),
                    speed_factor: way.speed_factor,
                });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn factor(tags: &[(&str, &str)]) -> Option<f64> {
        foot_speed_factor(tags.iter().copied())
    }

    #[test]
    fn walkable_highways_are_kept() {
        assert_eq!(factor(&[("highway", "footway")]), Some(1.0));
        assert_eq!(factor(&[("highway", "residential")]), Some(1.0));
        assert_eq!(factor(&[("highway", "primary")]), Some(1.0));
        assert_eq!(factor(&[("highway", "steps")]), Some(STEPS_SPEED_FACTOR));
    }

    #[test]
    fn motorways_and_motor_roads_are_always_excluded() {
        for highway in ["motorway", "motorway_link", "trunk", "trunk_link"] {
            assert_eq!(factor(&[("highway", highway)]), None, "{highway}");
            assert_eq!(
                factor(&[("highway", highway), ("foot", "yes")]),
                None,
                "{highway}"
            );
        }
        assert_eq!(
            factor(&[("highway", "primary"), ("motorroad", "yes")]),
            None
        );
    }

    #[test]
    fn other_means_of_transport_are_excluded() {
        assert_eq!(factor(&[("highway", "footway"), ("route", "ferry")]), None);
        assert_eq!(
            factor(&[("highway", "footway"), ("conveying", "yes")]),
            None
        );
        assert_eq!(
            factor(&[("highway", "path"), ("aerialway", "cable_car")]),
            None
        );
        assert_eq!(
            factor(&[("highway", "service"), ("railway", "funicular")]),
            None
        );
        assert_eq!(factor(&[("route", "ferry")]), None);
        assert_eq!(factor(&[("railway", "rail")]), None);
        // A platform or a former rail line turned into a path can be walked on.
        assert_eq!(
            factor(&[("highway", "platform"), ("railway", "platform")]),
            Some(1.0)
        );
        assert_eq!(
            factor(&[("highway", "path"), ("railway", "abandoned")]),
            Some(1.0)
        );
    }

    #[test]
    fn non_walkable_highway_values_are_excluded() {
        for highway in [
            "construction",
            "proposed",
            "raceway",
            "bus_guideway",
            "escape",
        ] {
            assert_eq!(factor(&[("highway", highway)]), None, "{highway}");
        }
        assert_eq!(factor(&[("building", "yes")]), None);
    }

    #[test]
    fn access_tags_are_respected() {
        for foot in ["no", "private", "use_sidepath"] {
            assert_eq!(factor(&[("highway", "residential"), ("foot", foot)]), None);
        }
        assert_eq!(
            factor(&[("highway", "service"), ("access", "private")]),
            None
        );
        assert_eq!(factor(&[("highway", "service"), ("access", "no")]), None);
        assert_eq!(
            factor(&[("highway", "service"), ("access", "no"), ("foot", "yes")]),
            Some(1.0)
        );
        assert_eq!(
            factor(&[
                ("highway", "track"),
                ("access", "private"),
                ("foot", "permissive")
            ]),
            Some(1.0)
        );
    }
}
