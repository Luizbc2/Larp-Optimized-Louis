//! Warm material variants under a small residency budget. Limit first-use
//! waits for cached mesh pipelines once world rendering is established.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

use super::created::Listed;

const MESH_LIMIT: usize = 1024;
const FAMILY_LIMIT: usize = 8;
const RAM_FLOOR: u64 = 3 << 30;
const WORLD_FRAMES: u64 = 120;
pub(super) const WAIT_BUDGET: Duration = Duration::from_millis(8);

static WORLD: AtomicU64 = AtomicU64::new(0);
static RESIDENT: AtomicU64 = AtomicU64::new(0);
static WAITS: AtomicU64 = AtomicU64::new(0);
static DEFERRED: AtomicU64 = AtomicU64::new(0);
static QUADS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_CITY_PIPELINES").is_some_and(|v| v == "1"))
}

pub(super) fn established_world() -> bool {
    WORLD.load(Relaxed) >= WORLD_FRAMES
}

pub(crate) fn world_frame() {
    if enabled() && !established_world() {
        WORLD.fetch_add(1, Relaxed);
    }
}

pub(super) fn use_budget(established: bool, warmed: bool, meshes: bool, lasting: bool) -> bool {
    established && warmed && meshes && !lasting
}

fn material(p: &Listed) -> Option<(&str, &str)> {
    let mesh = p
        .shaders
        .iter()
        .find(|(stage, _)| *stage == "mesh")?
        .1
        .as_str();
    let pixel = p
        .shaders
        .iter()
        .find(|(stage, _)| *stage == "pixel")?
        .1
        .as_str();
    Some((mesh, pixel))
}

struct Selection<'a> {
    remaining: usize,
    families: HashMap<(&'a str, &'a str), usize>,
}

impl<'a> Selection<'a> {
    fn new(families: impl Iterator<Item = (&'a str, &'a str)>, limit: usize) -> Self {
        Self {
            remaining: limit,
            families: families.map(|material| (material, FAMILY_LIMIT)).collect(),
        }
    }

    fn admit(&mut self, material: (&'a str, &'a str)) -> bool {
        let Some(remaining_in_family) = self.families.get_mut(&material) else {
            return false;
        };
        if *remaining_in_family == 0 || self.remaining == 0 {
            return false;
        }
        *remaining_in_family -= 1;
        self.remaining -= 1;
        true
    }
}

// Give previously slow shader families a share of the existing residency cap.
const HOT_LIMIT: usize = 320;
const HOT_FAMILY_LIMIT: usize = 24;
const PROFILE_LIMIT: usize = 32;

type Family<'a> = (&'a str, &'a str, &'a str);

fn family(pipeline: &Listed) -> Option<Family<'_>> {
    let geometry = pipeline.shaders.iter().find(|(stage, _)| *stage == "mesh")
        .or_else(|| pipeline.shaders.iter().find(|(stage, _)| *stage == "vertex"))?;
    let pixel = pipeline.shaders.iter().find(|(stage, _)| *stage == "pixel")
        .map_or("-", |(_, hash)| hash.as_str());
    Some((geometry.0, geometry.1.as_str(), pixel))
}

#[derive(Debug, PartialEq, Eq)]
struct Hot<'a> {
    wait_ms: u32,
    family: Family<'a>,
    exact: Option<&'a str>,
}

fn profile(text: &str) -> Vec<Hot<'_>> {
    fn hex(s: &str, len: usize) -> bool {
        s.len() == len && s.bytes().all(|c| c.is_ascii_hexdigit())
    }
    let mut hot: Vec<_> = text.split(',').take(PROFILE_LIMIT * 2).filter_map(|line| {
        let mut parts = line.split('|');
        let wait_ms = parts.next()?.parse().ok()?;
        let stage = parts.next()?;
        let geometry = parts.next()?;
        let pixel = parts.next()?;
        let key = parts.next()?;
        if wait_ms == 0 || !matches!(stage, "mesh" | "vertex") || !hex(geometry, 16)
            || !(pixel == "-" || hex(pixel, 16)) || !(key == "-" || hex(key, 32)) || parts.next().is_some()
        {
            return None;
        }
        Some(Hot { wait_ms, family: (stage, geometry, pixel), exact: (key != "-").then_some(key) })
    }).collect();
    hot.sort_by_key(|row| std::cmp::Reverse(row.wait_ms));
    hot.truncate(PROFILE_LIMIT);
    hot
}

fn hot_variants(list: &[Listed], drawn: &HashSet<String>, hot: &[Hot<'_>]) -> HashSet<String> {
    if hot.is_empty() {
        return HashSet::new();
    }

    let mut families = HashMap::new();
    let mut exact = HashMap::new();
    for row in hot.iter().rev() {
        families.insert(row.family, row.wait_ms);
        if let Some(key) = row.exact {
            exact.insert(key, row.wait_ms);
        }
    }
    let mut candidates = Vec::new();
    for pipeline in list {
        let Some(family) = family(pipeline) else { continue };
        let Some(&wait_ms) = families.get(&family) else { continue };
        let key = pipeline.key();
        if !drawn.contains(&key) {
            candidates.push((family, key, wait_ms));
        }
    }
    // Exact observations go first. Shader identity is only a scheduling hint:
    // each pipeline is still created from its original, exact graphics state.
    candidates.sort_by_key(|(_, key, wait_ms)| {
        (std::cmp::Reverse(exact.get(key.as_str()).copied().unwrap_or(0)), std::cmp::Reverse(*wait_ms))
    });
    let mut counts = HashMap::new();
    let mut selected = HashSet::new();
    for (family, key, _) in candidates {
        let count = counts.entry(family).or_insert(0);
        if *count < HOT_FAMILY_LIMIT && selected.insert(key) {
            *count += 1;
            if selected.len() == HOT_LIMIT {
                break;
            }
        }
    }
    selected
}

pub(super) fn warm_variants(list: &[Listed], drawn: &HashSet<String>) -> HashSet<String> {
    if !enabled() || drawn.is_empty() || !ram_available() {
        return HashSet::new();
    }

    let profile_text = std::env::var("LARP_CITY_HOT_PIPELINES").unwrap_or_default();
    let hot = profile(&profile_text);
    let mut keys = hot_variants(list, drawn, &hot);
    let profiled = keys.len();

    // Original pipeline descriptors and cache keys stay exact. Shader
    // identity here only prioritizes related variants for residency.
    let catalog = list
        .iter()
        .filter_map(|pipeline| {
            let material = material(pipeline)?;
            Some((material, pipeline.key()))
        })
        .collect::<Vec<_>>();
    let mut selected = Selection::new(
        catalog
            .iter()
            .filter(|(_, key)| drawn.contains(key))
            .map(|&(material, _)| material),
        MESH_LIMIT - keys.len(),
    );
    keys.reserve(MESH_LIMIT - keys.len());
    for (material, key) in catalog {
        if !drawn.contains(&key) && !keys.contains(&key) && selected.admit(material) {
            keys.insert(key);
        }
        if selected.remaining == 0 {
            break;
        }
    }
    tracing::info!(
        carry = keys.len(),
        profiled,
        profile_entries = hot.len(),
        cap = MESH_LIMIT,
        "city pipelines: extra graphics variants selected"
    );
    keys
}

/// Give the workers previously measured long compiles early in the menu
/// warmup, using the exact graphics state recorded in the catalog.
pub(super) fn warm_slowest_first(list: &mut [Listed]) {
    if !enabled() {
        return;
    }
    let text = std::env::var("LARP_CITY_HOT_PIPELINES").unwrap_or_default();
    let hot = profile(&text);
    let mut exact: HashMap<_, HashMap<_, _>> = HashMap::new();
    for row in hot.iter().rev() {
        if let Some(key) = row.exact {
            exact.entry(row.family).or_default().insert(key, row.wait_ms);
        }
    }
    if exact.is_empty() {
        return;
    }
    let mut prioritized = 0;
    list.sort_by_cached_key(|pipeline| {
        let wait = family(pipeline)
            .and_then(|family| exact.get(&family))
            .and_then(|waits| waits.get(pipeline.key().as_str()).copied())
            .unwrap_or_default();
        prioritized += usize::from(wait != 0);
        std::cmp::Reverse(wait)
    });
    tracing::info!(prioritized, "city pipelines: queued known slow compiles first");
}

pub(super) fn ram_available() -> bool {
    crate::host::available_physical_ram().is_some_and(|bytes| bytes >= RAM_FLOOR)
}

/// Additional residency gives way when there is little physical RAM left.
/// Check periodically while preloading. The extra selection is itself capped.
pub(super) fn permit_retention() -> bool {
    use std::sync::atomic::AtomicBool;
    static CHECKED: AtomicU64 = AtomicU64::new(0);
    static ROOM: AtomicBool = AtomicBool::new(true);
    if CHECKED.fetch_add(1, Relaxed).is_multiple_of(64) {
        ROOM.store(ram_available(), Relaxed);
    }
    ROOM.load(Relaxed)
}

pub(super) fn resident() {
    RESIDENT.fetch_add(1, Relaxed);
}

pub(super) fn budget_result(deferred: bool) {
    WAITS.fetch_add(1, Relaxed);
    if deferred {
        DEFERRED.fetch_add(1, Relaxed);
    }
}

pub(super) fn quad_fallback() {
    QUADS.fetch_add(1, Relaxed);
}

pub(crate) fn report() {
    if enabled() {
        tracing::info!(
            extra_resident = RESIDENT.load(Relaxed),
            budgeted_mesh_requests = WAITS.load(Relaxed),
            deferred_mesh_requests = DEFERRED.load(Relaxed),
            fallback_quads = QUADS.load(Relaxed),
            "city pipelines (since launch)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_the_total_and_uses_only_known_material_families() {
        let mut selection = Selection::new(
            [("mesh-a", "pixel-a"), ("mesh-b", "pixel-b")].into_iter(),
            10,
        );
        assert!(!selection.admit(("mesh-a", "pixel-b")));
        for _ in 0..8 {
            assert!(selection.admit(("mesh-a", "pixel-a")));
        }
        assert!(!selection.admit(("mesh-a", "pixel-a")));
        assert!(selection.admit(("mesh-b", "pixel-b")));
        assert!(selection.admit(("mesh-b", "pixel-b")));
        assert!(!selection.admit(("mesh-b", "pixel-b")));
    }

    #[test]
    fn prioritizes_measured_waits_and_ignores_malformed_profile_rows() {
        let text = concat!(
            "200|mesh|0123456789abcdef|-|-,",
            "900|vertex|fedcba9876543210|0123456789abcdef|0123456789abcdef0123456789abcdef,",
            "800|compute|fedcba9876543210|-|-,",
            "700|mesh|nohash|-|-,",
            "600|mesh|0123456789abcdef|-|-|extra"
        );
        let hot = profile(text);
        assert_eq!(hot.len(), 2);
        assert_eq!(hot[0].wait_ms, 900);
        assert_eq!(hot[0].exact, Some("0123456789abcdef0123456789abcdef"));
        assert_eq!(hot[1].family, ("mesh", "0123456789abcdef", "-"));
        assert_eq!(hot[1].exact, None);
    }

    #[test]
    fn only_budgets_warmed_meshes_in_play_if_their_output_can_be_repeated() {
        assert!(use_budget(true, true, true, false));
        assert!(!use_budget(false, true, true, false));
        assert!(!use_budget(true, false, true, false));
        assert!(!use_budget(true, true, false, false));
        assert!(!use_budget(true, true, true, true));
    }
}
