//! V24 Project Discovery sample catalog, geometric gate grading,
//! and multi-player consensus persistence helpers.
#![forbid(unsafe_code)]

use crate::services::project_discovery::{
    ProjectDiscoveryStore, ProjectDiscoveryTaskData, ACTIVE_PROJECT_ID,
};
use eve_db::WorldStateSnapshot;
use eve_proto::PyRep;
use std::collections::HashMap;

/// Authentic V24 tutorial sample UUIDs from `projectdiscovery/client/projects/covid/gameplaymodes/tutorial/{twogates,tryuntilpass}.pyj`.
const V24_TRAINING_SAMPLE_UUIDS: [&str; 5] = [
    "ed134308-e080-49bc-be56-169a5f839c96",
    "be362d8b-4ff4-448b-877f-23b8c2cb4fe0",
    "eb4c6403-e878-43cf-a009-9c8c566ae90f",
    "21cbef0c-684e-4a4c-b1fe-be6e24d894c2",
    "ff9f9a21-954b-4c1c-9a54-16b21cf17670",
];

pub use eve_db::TaskVoteBucket;

/// Control task cadence: every 5th sample (`task_idx % CONTROL_TASK_INTERVAL == 0`) is graded
/// against deterministic `control_solution_polygon(task_idx)` rather than crowd consensus.
pub const CONTROL_TASK_INTERVAL: i64 = 5;

/// Returns `true` when `task_idx` is a control task graded against ground truth.
pub fn is_control_task(task_idx: i64) -> bool {
    task_idx % CONTROL_TASK_INTERVAL == 0
}

/// Deterministic UUID-v4 style identifier for flow cytometry sample indices.
pub fn sample_uuid_for_index(task_idx: i64) -> String {
    let u = task_idx.unsigned_abs().wrapping_add(1);
    let p1 = (u.wrapping_mul(0x9E37_79B9_7F4A_7C15)) as u32;
    let p2 = (u.wrapping_mul(0xBF58_476D_1CE4_E5B9) >> 16) as u16;
    let p3 = (0x4000u16) | (((u.wrapping_mul(0x94D0_49BB_1331_11EB) >> 20) as u16) & 0x0FFF);
    let p4 = (0x8000u16) | (((u.wrapping_mul(0xD6E8_FEB8_6659_FD93) >> 24) as u16) & 0x3FFF);
    let p5 = u.wrapping_mul(0xA5A3_5625_E514_57A9) & 0xFFFF_FFFF_FFFF;
    format!("{p1:08x}-{p2:04x}-{p3:04x}-{p4:04x}-{p5:012x}")
}

/// Normalized `[0.0..=1.0]` primary Lymphocyte cluster center for sample `task_idx`.
pub fn sample_target_center_norm(task_idx: i64) -> [f64; 2] {
    let ux = ((task_idx.unsigned_abs().wrapping_mul(73)).wrapping_add(19) % 50) as f64 / 100.0;
    let uy = ((task_idx.unsigned_abs().wrapping_mul(41)).wrapping_add(23) % 50) as f64 / 100.0;
    [0.22 + ux, 0.22 + uy]
}

/// Build an authentic flow cytometry sample task with normalized & pixel-space PBMC gate geometry.
pub fn build_sample_task(
    task_idx: i64,
    project_id: &str,
    samples: i64,
) -> ProjectDiscoveryTaskData {
    let task_type = if is_control_task(task_idx) {
        "control"
    } else {
        "standard"
    };
    let sample_uuid = sample_uuid_for_index(task_idx);
    let [nx, ny] = sample_target_center_norm(task_idx);
    let c1_x = (nx * SAMPLE_IMAGE_PIXEL_EXTENT).round();
    let c1_y = (ny * SAMPLE_IMAGE_PIXEL_EXTENT).round();
    let c2_x = (((nx + 0.28).min(0.88)) * SAMPLE_IMAGE_PIXEL_EXTENT).round();
    let c2_y = (((ny + 0.24).min(0.88)) * SAMPLE_IMAGE_PIXEL_EXTENT).round();
    let url = format!("https://projectdiscovery.eveonline.com/{project_id}/tasks/{task_idx}");

    let mut payload = serde_json::json!({
        "task_id": format!("task_{task_idx}"),
        "task_uuid": sample_uuid,
        "task_number": task_idx,
        "project_id": project_id,
        "url": url,
        "samples": samples,
        "fetch_count": 0,
        "task_type": task_type,
        "experiment": {
            "cell_type": "Peripheral Blood Mononuclear Cells (PBMC)",
            "fluorophores": ["FITC", "PE", "PerCP-Cy5.5", "APC"],
            "markers": ["CD3", "CD4", "CD8", "CD19"],
            "panel_id": format!("PANEL-{project_id}-{task_idx:04}")
        },
        "assets": {
            "image_url": format!("https://projectdiscovery.eveonline.com/assets/{project_id}/{sample_uuid}.png"),
            "thumbnail_url": format!("https://projectdiscovery.eveonline.com/assets/{project_id}/{sample_uuid}_thumb.png")
        },
        "gate_template": {
            "channels": ["FSC-A", "SSC-A"],
            "min_vertices": 3,
            "max_vertices": 12
        },
        "clusters": [
            {"id": 1, "name": "Lymphocytes", "center_norm": [nx, ny], "center": [c1_x, c1_y], "radius": 48.0, "events": 4500},
            {"id": 2, "name": "Monocytes", "center": [c2_x, c2_y], "radius": 40.0, "events": 1800}
        ]
    });
    if task_type == "control" {
        payload["control_solution"] = serde_json::json!([
            [nx - 0.12, ny - 0.12],
            [nx + 0.12, ny - 0.12],
            [nx + 0.12, ny + 0.12],
            [nx - 0.12, ny + 0.12]
        ]);
    }

    ProjectDiscoveryTaskData {
        task_id: format!("task_{task_idx}"),
        task_number: task_idx,
        project_id: project_id.to_string(),
        url,
        samples,
        fetch_count: 0,
        task_type: Some(task_type.to_string()),
        payload_json: Some(payload.to_string()),
    }
}

/// Build an authentic V24 tutorial training task using real `twogates.pyj` / `tryuntilpass.pyj` sample UUIDs
/// and multi-vertex PBMC polygon ground truth.
pub fn build_training_task_response(task_num: i64, current_level: i64) -> PyRep {
    let idx = usize::try_from(task_num.saturating_sub(1)).unwrap_or(0);
    let sample_uuid = V24_TRAINING_SAMPLE_UUIDS
        .get(idx)
        .map(|s| (*s).to_string())
        .unwrap_or_else(|| sample_uuid_for_index(task_num.saturating_add(10_000)));
    let [nx, ny] = sample_target_center_norm(task_num);
    let poly_pts = vec![
        PyRep::List(vec![PyRep::Real(nx - 0.10), PyRep::Real(ny - 0.10)]),
        PyRep::List(vec![PyRep::Real(nx + 0.10), PyRep::Real(ny - 0.10)]),
        PyRep::List(vec![PyRep::Real(nx + 0.10), PyRep::Real(ny + 0.10)]),
        PyRep::List(vec![PyRep::Real(nx - 0.10), PyRep::Real(ny + 0.10)]),
    ];
    let solution = PyRep::List(vec![PyRep::List(poly_pts)]);
    PyRep::keyval([
        ("task_id", PyRep::String(sample_uuid.clone())),
        ("taskId", PyRep::String(sample_uuid.clone())),
        ("taskID", PyRep::String(sample_uuid.clone())),
        ("level", PyRep::Integer(current_level)),
        ("task_number", PyRep::Integer(task_num)),
        ("project_id", PyRep::String(ACTIVE_PROJECT_ID.into())),
        ("solution", solution),
        (
            "url",
            PyRep::String(format!(
                "https://projectdiscovery.eveonline.com/{ACTIVE_PROJECT_ID}/training/{sample_uuid}"
            )),
        ),
    ])
}

/// Minimum 2D polygon IoU required to consider a classification accurate.
pub const CONTROL_IOU_ACCURACY_THRESHOLD: f64 = 0.35;
const SAMPLE_IMAGE_PIXEL_EXTENT: f64 = 512.0;
const CONTROL_HALF_EXTENT: f64 = 0.12;
const MIN_POLYGON_AREA_NORM: f64 = 1e-7;
const MAX_SUBMITTED_COORD_ABS: f64 = 1e6;
const MAX_POLYGONS_PER_SUBMISSION: usize = 32;
const MAX_VERTICES_PER_POLYGON: usize = 256;
const MAX_TOTAL_VERTICES_PER_SUBMISSION: usize = 512;
const MAX_JSON_CLASSIFICATION_BYTES: usize = 65_536;
const MAX_PAYLOAD_DEPTH: usize = 8;
pub(crate) const MAX_CACHED_TASKS: usize = 64;
pub(crate) const MAX_VOTE_SUBMISSIONS_PER_TASK: usize = 64;
const CENTROID_GRID_SAMPLES: usize = 64;
const FIRST_RESPONDER_MIN_AREA_NORM: f64 = 5e-4;
const FIRST_RESPONDER_MAX_AREA_NORM: f64 = 0.50;
const FIRST_RESPONDER_MAX_CENTER_DIST: f64 = 0.65;
const CANVAS_BOUNDS_MIN: f64 = -0.05;
const CANVAS_BOUNDS_MAX: f64 = 1.05;
const PIP_GRID_SAMPLES: usize = 160;
/// Canonical V24 `projectdiscovery/client/projects/covid/gameplaymodes/covidproject.pyj`
/// top-level classification container key (`{'skip': False, 'polygons': [...]}`).
const POLYGON_CONTAINER_KEY: &str = "polygons";
/// Canonical V24 `drawingpolygon/polygon.pyj::get_data` per-polygon dictionary key
/// (`{'vertices': [[x, y], ...]}`).
const POLYGON_VERTICES_KEY: &str = "vertices";
const CROWD_CONSENSUS_POLYGONS_KEY: &str = "crowd_consensus_polygons";

/// Canonical normalized `[0.0..=1.0]` ground-truth gate square for sample `task_idx`.
pub fn control_solution_polygon(task_idx: i64) -> Vec<[f64; 2]> {
    let [nx, ny] = sample_target_center_norm(task_idx);
    square_polygon(nx, ny, CONTROL_HALF_EXTENT)
}

fn square_polygon(cx: f64, cy: f64, half: f64) -> Vec<[f64; 2]> {
    vec![
        [cx - half, cy - half],
        [cx + half, cy - half],
        [cx + half, cy + half],
        [cx - half, cy + half],
    ]
}

fn dist_sq(a: [f64; 2], b: [f64; 2]) -> f64 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    dx * dx + dy * dy
}

fn cross_2d(origin: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - origin[0]) * (b[1] - origin[1]) - (a[1] - origin[1]) * (b[0] - origin[0])
}

fn signed_polygon_area(poly: &[[f64; 2]]) -> f64 {
    if poly.len() < 3 {
        return 0.0;
    }
    let origin = poly[0];
    let mut twice_area = 0.0_f64;
    for i in 0..poly.len() {
        let a = poly[i];
        let b = poly[(i + 1) % poly.len()];
        twice_area += cross_2d(origin, a, b);
    }
    0.5 * twice_area
}

fn pyrep_finite_f64(rep: &PyRep) -> Option<f64> {
    let val = match rep {
        PyRep::Real(r) => *r,
        PyRep::Integer(i) => *i as f64,
        _ => return None,
    };
    if val.is_finite() && val.abs() <= MAX_SUBMITTED_COORD_ABS {
        Some(val)
    } else {
        None
    }
}

fn json_value_to_pyrep(val: &serde_json::Value, depth: usize) -> Option<PyRep> {
    if depth > MAX_PAYLOAD_DEPTH {
        return None;
    }
    match val {
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(PyRep::Integer(i))
            } else {
                let f = n.as_f64().filter(|v| v.is_finite())?;
                Some(PyRep::Real(f))
            }
        }
        serde_json::Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(json_value_to_pyrep(item, depth + 1)?);
            }
            Some(PyRep::List(out))
        }
        serde_json::Value::Object(map) => {
            let mut entries = Vec::with_capacity(map.len());
            for (k, v) in map {
                entries.push((PyRep::String(k.clone()), json_value_to_pyrep(v, depth + 1)?));
            }
            Some(PyRep::Dict(entries))
        }
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::String(_) => {
            Some(PyRep::None)
        }
    }
}

fn lookup_dict_field<'a>(entries: &'a [(PyRep, PyRep)], key: &str) -> Option<&'a PyRep> {
    entries.iter().find_map(|(k, v)| (k.as_str() == Some(key)).then_some(v))
}

fn parse_pyrep_point(rep: &PyRep) -> Option<[f64; 2]> {
    match rep {
        PyRep::List(items) | PyRep::Tuple(items) if items.len() == 2 => {
            let x = pyrep_finite_f64(&items[0])?;
            let y = pyrep_finite_f64(&items[1])?;
            Some([x, y])
        }
        PyRep::Dict(entries) => {
            let x = pyrep_finite_f64(lookup_dict_field(entries, "x")?)?;
            let y = pyrep_finite_f64(lookup_dict_field(entries, "y")?)?;
            Some([x, y])
        }
        PyRep::KeyVal(entries) => {
            let x = pyrep_finite_f64(entries.get("x")?)?;
            let y = pyrep_finite_f64(entries.get("y")?)?;
            Some([x, y])
        }
        _ => None,
    }
}

fn parse_pyrep_point_list(items: &[PyRep]) -> Option<Vec<[f64; 2]>> {
    if items.len() < 3 || items.len() > MAX_VERTICES_PER_POLYGON {
        return None;
    }
    let mut pts = Vec::with_capacity(items.len());
    for item in items {
        pts.push(parse_pyrep_point(item)?);
    }
    Some(pts)
}

fn parse_single_polygon_item(rep: &PyRep) -> Option<Vec<[f64; 2]>> {
    match rep {
        PyRep::List(items) | PyRep::Tuple(items) => parse_pyrep_point_list(items),
        PyRep::Dict(entries) => {
            let sub = lookup_dict_field(entries, POLYGON_VERTICES_KEY)?;
            match sub {
                PyRep::List(items) | PyRep::Tuple(items) => parse_pyrep_point_list(items),
                _ => None,
            }
        }
        PyRep::KeyVal(entries) => {
            let sub = entries.get(POLYGON_VERTICES_KEY)?;
            match sub {
                PyRep::List(items) | PyRep::Tuple(items) => parse_pyrep_point_list(items),
                _ => None,
            }
        }
        _ => None,
    }
}

fn parse_polygon_sequence(items: &[PyRep]) -> Option<Vec<Vec<[f64; 2]>>> {
    if let Some(pts) = parse_pyrep_point_list(items) {
        return Some(vec![pts]);
    }
    if items.is_empty() || items.len() > MAX_POLYGONS_PER_SUBMISSION {
        return None;
    }
    let mut polys = Vec::with_capacity(items.len());
    let mut total_verts = 0usize;
    for item in items {
        let poly = parse_single_polygon_item(item)?;
        total_verts += poly.len();
        if total_verts > MAX_TOTAL_VERTICES_PER_SUBMISSION {
            return None;
        }
        polys.push(poly);
    }
    Some(polys)
}

fn parse_polygon_list_rep(rep: &PyRep) -> Option<Vec<Vec<[f64; 2]>>> {
    match rep {
        PyRep::List(items) | PyRep::Tuple(items) => parse_polygon_sequence(items),
        _ => None,
    }
}

fn parse_classification_container(rep: &PyRep) -> Option<Vec<Vec<[f64; 2]>>> {
    match rep {
        PyRep::Dict(entries) => {
            let sub = lookup_dict_field(entries, POLYGON_CONTAINER_KEY)?;
            parse_polygon_list_rep(sub)
        }
        PyRep::KeyVal(entries) => {
            let sub = entries.get(POLYGON_CONTAINER_KEY)?;
            parse_polygon_list_rep(sub)
        }
        PyRep::List(items) | PyRep::Tuple(items) => parse_polygon_sequence(items),
        _ => None,
    }
}

fn parse_raw_polygons_from_pyrep(rep: &PyRep) -> Option<Vec<Vec<[f64; 2]>>> {
    let unwrapped = match rep {
        PyRep::Object { args, .. } => args.as_ref(),
        other => other,
    };
    if let PyRep::String(raw) = unwrapped {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.len() > MAX_JSON_CLASSIFICATION_BYTES
            || !(trimmed.starts_with('{') || trimmed.starts_with('['))
        {
            return None;
        }
        let val: serde_json::Value = serde_json::from_str(trimmed).ok()?;
        let py = json_value_to_pyrep(&val, 0)?;
        return parse_classification_container(&py);
    }
    parse_classification_container(unwrapped)
}

fn clean_single_polygon(pts: &[[f64; 2]]) -> Option<Vec<[f64; 2]>> {
    if pts.len() < 3 || pts.len() > MAX_VERTICES_PER_POLYGON {
        return None;
    }
    let mut dedup: Vec<[f64; 2]> = Vec::with_capacity(pts.len());
    for &[x, y] in pts {
        let p = [x, y];
        if !p[0].is_finite()
            || !p[1].is_finite()
            || !(CANVAS_BOUNDS_MIN..=CANVAS_BOUNDS_MAX).contains(&p[0])
            || !(CANVAS_BOUNDS_MIN..=CANVAS_BOUNDS_MAX).contains(&p[1])
        {
            return None;
        }
        if dedup.last().is_none_or(|&prev| dist_sq(prev, p) > 1e-18) {
            dedup.push(p);
        }
    }
    if dedup.len() > 1 && dist_sq(dedup[0], dedup[dedup.len() - 1]) <= 1e-18 {
        dedup.pop();
    }
    if dedup.len() < 3 {
        return None;
    }
    // Strip intermediate collinear vertices lying strictly along a straight edge.
    let n = dedup.len();
    let mut cleaned = Vec::with_capacity(n);
    for i in 0..n {
        let prev = dedup[(i + n - 1) % n];
        let curr = dedup[i];
        let next = dedup[(i + 1) % n];
        let ab = [curr[0] - prev[0], curr[1] - prev[1]];
        let bc = [next[0] - curr[0], next[1] - curr[1]];
        let cross = ab[0] * bc[1] - ab[1] * bc[0];
        let dot = ab[0] * bc[0] + ab[1] * bc[1];
        let tol = 1e-12 * dist_sq(prev, curr).max(dist_sq(curr, next)).max(1e-18);
        if cross.abs() <= tol && dot > 0.0 {
            continue;
        }
        cleaned.push(curr);
    }
    if cleaned.len() < 3 {
        return None;
    }
    let area = signed_polygon_area(&cleaned);
    if !area.is_finite() || area.abs() <= MIN_POLYGON_AREA_NORM {
        return None;
    }
    if area < 0.0 {
        cleaned.reverse();
    }
    Some(cleaned)
}

/// Extract and validate normalized (`[-0.05..=1.05]`) non-degenerate 2D gate polygons
/// (`>= 3` finite vertices per polygon) from a V24 client classification payload
/// (`{"polygons": [{"vertices": [[x, y], ...]}]}` or direct polygon list).
/// Per V24 `drawingpolygon/drawingarea.pyj::transform_coordinates_to_proportions`, coordinates
/// are strictly normalized; unnormalized pixel coordinates are rejected instead of rescaled.
/// Never reads or honors client-supplied accuracy override keys (`accurate`, `is_accurate`, `consensus`).
pub(crate) fn extract_submission_polygons(rep: &PyRep) -> Option<Vec<Vec<[f64; 2]>>> {
    let raw_polys = parse_raw_polygons_from_pyrep(rep)?;
    if raw_polys.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(raw_polys.len());
    for poly in &raw_polys {
        out.push(clean_single_polygon(poly)?);
    }
    Some(out)
}

#[cfg(test)]
pub(crate) fn polygons_to_pyrep(polys: &[Vec<[f64; 2]>]) -> PyRep {
    PyRep::List(
        polys
            .iter()
            .map(|poly| {
                PyRep::List(
                    poly.iter()
                        .map(|&[x, y]| PyRep::Tuple(vec![PyRep::Real(x), PyRep::Real(y)]))
                        .collect(),
                )
            })
            .collect(),
    )
}

fn point_in_or_on_ccw_triangle(p: [f64; 2], a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> bool {
    cross_2d(a, b, p) >= -1e-12
        && cross_2d(b, c, p) >= -1e-12
        && cross_2d(c, a, p) >= -1e-12
}

fn triangle_area(tri: [[f64; 2]; 3]) -> f64 {
    0.5 * cross_2d(tri[0], tri[1], tri[2]).abs()
}

fn point_on_segment(p: [f64; 2], a: [f64; 2], b: [f64; 2], eps: f64) -> bool {
    p[0] >= a[0].min(b[0]) - eps
        && p[0] <= a[0].max(b[0]) + eps
        && p[1] >= a[1].min(b[1]) - eps
        && p[1] <= a[1].max(b[1]) + eps
}

fn segments_intersect(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> bool {
    let eps = 1e-11;
    if a[0].max(b[0]) + eps < c[0].min(d[0])
        || c[0].max(d[0]) + eps < a[0].min(b[0])
        || a[1].max(b[1]) + eps < c[1].min(d[1])
        || c[1].max(d[1]) + eps < a[1].min(b[1])
    {
        return false;
    }
    let o1 = cross_2d(a, b, c);
    let o2 = cross_2d(a, b, d);
    let o3 = cross_2d(c, d, a);
    let o4 = cross_2d(c, d, b);

    // Exact sign checks prevent edge-length tolerance floors from masking real transverse crossings.
    let ab_straddles = (o1 > 0.0 && o2 < 0.0) || (o1 < 0.0 && o2 > 0.0);
    let cd_straddles = (o3 > 0.0 && o4 < 0.0) || (o3 < 0.0 && o4 > 0.0);
    if ab_straddles && cd_straddles {
        return true;
    }

    let tol_ab = eps * dist_sq(a, b).sqrt();
    let tol_cd = eps * dist_sq(c, d).sqrt();
    (o1.abs() <= tol_ab && point_on_segment(c, a, b, eps))
        || (o2.abs() <= tol_ab && point_on_segment(d, a, b, eps))
        || (o3.abs() <= tol_cd && point_on_segment(a, c, d, eps))
        || (o4.abs() <= tol_cd && point_on_segment(b, c, d, eps))
}

fn adjacent_edges_overlap(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> bool {
    let ab = [b[0] - a[0], b[1] - a[1]];
    let bc = [c[0] - b[0], c[1] - b[1]];
    let len_ab = (ab[0] * ab[0] + ab[1] * ab[1]).sqrt();
    let len_bc = (bc[0] * bc[0] + bc[1] * bc[1]).sqrt();
    if len_ab == 0.0 || len_bc == 0.0 {
        return true;
    }
    let cross = ab[0] * bc[1] - ab[1] * bc[0];
    let dot = ab[0] * bc[0] + ab[1] * bc[1];
    cross.abs() <= 1e-11 * len_ab * len_bc && dot < 0.0
}

fn polygon_has_self_intersection(poly: &[[f64; 2]]) -> bool {
    let n = poly.len();
    for i in 0..n {
        let prev = poly[(i + n - 1) % n];
        let a = poly[i];
        let b = poly[(i + 1) % n];
        if adjacent_edges_overlap(prev, a, b) {
            return true;
        }
        for j in (i + 2)..n {
            if i == 0 && j == n - 1 {
                continue;
            }
            if segments_intersect(a, b, poly[j], poly[(j + 1) % n]) {
                return true;
            }
        }
    }
    false
}

fn ear_clip_triangulate_simple(poly: &[[f64; 2]]) -> Option<Vec<[[f64; 2]; 3]>> {
    if poly.len() < 3 {
        return None;
    }
    let signed_area = signed_polygon_area(poly);
    if !signed_area.is_finite() || signed_area.abs() <= MIN_POLYGON_AREA_NORM {
        return None;
    }
    let ccw_storage: Vec<[f64; 2]>;
    let poly_ccw: &[[f64; 2]] = if signed_area < 0.0 {
        ccw_storage = poly.iter().copied().rev().collect();
        &ccw_storage
    } else {
        poly
    };
    if poly_ccw.len() == 3 {
        return Some(vec![[poly_ccw[0], poly_ccw[1], poly_ccw[2]]]);
    }
    let poly_area = signed_area.abs();
    let mut rem: Vec<usize> = (0..poly_ccw.len()).collect();
    let mut tris = Vec::with_capacity(poly_ccw.len() - 2);
    while rem.len() > 3 {
        let len = rem.len();
        let mut clipped = false;
        for i in 0..len {
            let prev_idx = (i + len - 1) % len;
            let next_idx = (i + 1) % len;
            let a = poly_ccw[rem[prev_idx]];
            let b = poly_ccw[rem[i]];
            let c = poly_ccw[rem[next_idx]];
            if cross_2d(a, b, c) <= 1e-12 {
                continue;
            }
            let any_inside = (0..len).any(|j| {
                j != prev_idx
                    && j != i
                    && j != next_idx
                    && point_in_or_on_ccw_triangle(poly_ccw[rem[j]], a, b, c)
            });
            if !any_inside {
                tris.push([a, b, c]);
                rem.remove(i);
                clipped = true;
                break;
            }
        }
        if !clipped {
            return None;
        }
    }
    let a = poly_ccw[rem[0]];
    let b = poly_ccw[rem[1]];
    let c = poly_ccw[rem[2]];
    if cross_2d(a, b, c) <= 1e-12 {
        return None;
    }
    tris.push([a, b, c]);
    let tri_sum: f64 = tris.iter().map(|&t| triangle_area(t)).sum();
    if (tri_sum - poly_area).abs() > 1e-5 * poly_area.max(1e-6) {
        return None;
    }
    Some(tris)
}

#[cfg(test)]
fn ear_clip_triangulate(poly: &[[f64; 2]]) -> Option<Vec<[[f64; 2]; 3]>> {
    if poly.len() > 3 && polygon_has_self_intersection(poly) {
        return None;
    }
    ear_clip_triangulate_simple(poly)
}

fn bbox_of_points(pts: &[[f64; 2]]) -> [f64; 4] {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &[x, y] in pts {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    [min_x, min_y, max_x, max_y]
}

fn bboxes_overlap(a: [f64; 4], b: [f64; 4]) -> bool {
    !(a[2] <= b[0] || b[2] <= a[0] || a[3] <= b[1] || b[3] <= a[1])
}

fn sutherland_hodgman_triangle_inter_area(subj: [[f64; 2]; 3], clip_ccw: [[f64; 2]; 3]) -> f64 {
    let sb = bbox_of_points(&subj);
    let cb = bbox_of_points(&clip_ccw);
    if !bboxes_overlap(sb, cb) {
        return 0.0;
    }
    let mut output: Vec<[f64; 2]> = subj.to_vec();
    for e in 0..3 {
        let u = clip_ccw[e];
        let v = clip_ccw[(e + 1) % 3];
        if output.len() < 3 {
            return 0.0;
        }
        let input = output;
        output = Vec::with_capacity(input.len() + 2);
        let mut s = input[input.len() - 1];
        let mut d_s = cross_2d(u, v, s);
        for &curr in &input {
            let d_e = cross_2d(u, v, curr);
            let s_in = d_s >= -1e-12;
            let e_in = d_e >= -1e-12;
            if e_in {
                if !s_in {
                    let denom = d_s - d_e;
                    if denom.abs() > 1e-18 {
                        let t = (d_s / denom).clamp(0.0, 1.0);
                        output.push([s[0] + t * (curr[0] - s[0]), s[1] + t * (curr[1] - s[1])]);
                    }
                }
                output.push(curr);
            } else if s_in {
                let denom = d_s - d_e;
                if denom.abs() > 1e-18 {
                    let t = (d_s / denom).clamp(0.0, 1.0);
                    output.push([s[0] + t * (curr[0] - s[0]), s[1] + t * (curr[1] - s[1])]);
                }
            }
            s = curr;
            d_s = d_e;
        }
    }
    if output.len() < 3 {
        return 0.0;
    }
    signed_polygon_area(&output).abs()
}

fn triangulate_disjoint_set_simple(polys: &[Vec<[f64; 2]>]) -> Option<(Vec<[[f64; 2]; 3]>, f64)> {
    let mut per_poly = Vec::with_capacity(polys.len());
    let mut poly_bboxes = Vec::with_capacity(polys.len());
    let mut all_tris = Vec::new();
    let mut total_area = 0.0;
    for poly in polys {
        let tris = ear_clip_triangulate_simple(poly)?;
        total_area += tris.iter().map(|&t| triangle_area(t)).sum::<f64>();
        per_poly.push(tris);
        poly_bboxes.push(bbox_of_points(poly));
    }
    for i in 0..per_poly.len() {
        for j in (i + 1)..per_poly.len() {
            if !bboxes_overlap(poly_bboxes[i], poly_bboxes[j]) {
                continue;
            }
            for &ta in &per_poly[i] {
                for &tb in &per_poly[j] {
                    if sutherland_hodgman_triangle_inter_area(ta, tb) > 1e-9 {
                        return None;
                    }
                }
            }
        }
    }
    for tris in per_poly {
        all_tris.extend(tris);
    }
    Some((all_tris, total_area))
}

fn triangulate_disjoint_set(polys: &[Vec<[f64; 2]>]) -> Option<(Vec<[[f64; 2]; 3]>, f64)> {
    if polys.iter().any(|poly| poly.len() > 3 && polygon_has_self_intersection(poly)) {
        return None;
    }
    triangulate_disjoint_set_simple(polys)
}

fn point_in_polygon_even_odd(p: [f64; 2], poly: &[[f64; 2]]) -> bool {
    let mut inside = false;
    let n = poly.len();
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        if (a[1] > p[1]) != (b[1] > p[1]) {
            let x_inter = a[0] + (p[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
            if p[0] < x_inter {
                inside = !inside;
            }
        }
    }
    inside
}

fn polygons_bbox(polys: &[Vec<[f64; 2]>]) -> Option<[f64; 4]> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for poly in polys {
        for &[x, y] in poly {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    if min_x < max_x && min_y < max_y {
        Some([min_x, min_y, max_x, max_y])
    } else {
        None
    }
}

fn grid_union_area(polys: &[Vec<[f64; 2]>], bbox: [f64; 4]) -> f64 {
    let w = bbox[2] - bbox[0];
    let h = bbox[3] - bbox[1];
    if w <= 0.0 || h <= 0.0 {
        return 0.0;
    }
    let n = PIP_GRID_SAMPLES;
    let mut hits = 0usize;
    for iy in 0..n {
        let y = bbox[1] + ((iy as f64 + 0.5) / n as f64) * h;
        for ix in 0..n {
            let x = bbox[0] + ((ix as f64 + 0.5) / n as f64) * w;
            if polys.iter().any(|poly| point_in_polygon_even_odd([x, y], poly)) {
                hits += 1;
            }
        }
    }
    (hits as f64 / ((n * n) as f64)) * (w * h)
}

fn compute_polygons_iou_grid(sub_polys: &[Vec<[f64; 2]>], ref_polys: &[Vec<[f64; 2]>]) -> f64 {
    let (Some(sb), Some(rb)) = (polygons_bbox(sub_polys), polygons_bbox(ref_polys)) else {
        return 0.0;
    };
    let ub = [
        sb[0].min(rb[0]),
        sb[1].min(rb[1]),
        sb[2].max(rb[2]),
        sb[3].max(rb[3]),
    ];
    let uw = ub[2] - ub[0];
    let uh = ub[3] - ub[1];
    if uw <= 0.0 || uh <= 0.0 {
        return 0.0;
    }
    let n = PIP_GRID_SAMPLES;
    let mut inter_hits = 0usize;
    let mut union_hits = 0usize;
    for iy in 0..n {
        let y = ub[1] + ((iy as f64 + 0.5) / n as f64) * uh;
        for ix in 0..n {
            let x = ub[0] + ((ix as f64 + 0.5) / n as f64) * uw;
            let p = [x, y];
            let in_sub = sub_polys.iter().any(|poly| point_in_polygon_even_odd(p, poly));
            let in_ref = ref_polys.iter().any(|poly| point_in_polygon_even_odd(p, poly));
            if in_sub || in_ref {
                union_hits += 1;
                if in_sub && in_ref {
                    inter_hits += 1;
                }
            }
        }
    }
    if union_hits == 0 {
        0.0
    } else {
        (inter_hits as f64 / union_hits as f64).clamp(0.0, 1.0)
    }
}

fn compute_triangulated_iou(
    tris_a: &[[[f64; 2]; 3]],
    area_a: f64,
    tris_b: &[[[f64; 2]; 3]],
    area_b: f64,
) -> f64 {
    let mut inter_area = 0.0;
    for &ta in tris_a {
        for &tb in tris_b {
            inter_area += sutherland_hodgman_triangle_inter_area(ta, tb);
        }
    }
    let inter_clamped = inter_area.min(area_a).min(area_b);
    let union = (area_a + area_b - inter_clamped).max(0.0);
    if union <= 1e-12 {
        0.0
    } else {
        (inter_clamped / union).clamp(0.0, 1.0)
    }
}

/// Compute exact 2D Intersection-over-Union (`[0.0..=1.0]`) between submitted gate polygons and
/// reference gate polygons using ear-clipping triangulation + Sutherland-Hodgman clipping +
/// shoelace area, falling back to even-odd point-in-polygon grid integration for overlapping or
/// self-intersecting gates.
#[cfg(test)]
pub fn compute_polygons_iou(sub_polys: &[Vec<[f64; 2]>], ref_polys: &[Vec<[f64; 2]>]) -> f64 {
    if sub_polys.is_empty() || ref_polys.is_empty() {
        return 0.0;
    }
    let (Some(sb), Some(rb)) = (polygons_bbox(sub_polys), polygons_bbox(ref_polys)) else {
        return 0.0;
    };
    if !bboxes_overlap(sb, rb) {
        return 0.0;
    }
    if let (Some((tris_a, area_a)), Some((tris_b, area_b))) = (
        triangulate_disjoint_set(sub_polys),
        triangulate_disjoint_set(ref_polys),
    ) {
        return compute_triangulated_iou(&tris_a, area_a, &tris_b, area_b);
    }
    compute_polygons_iou_grid(sub_polys, ref_polys)
}

fn compute_prepared_iou(sub: &PreparedSubmission, ref_polys: &[Vec<[f64; 2]>]) -> f64 {
    if sub.polys.is_empty() || ref_polys.is_empty() {
        return 0.0;
    }
    let (Some(sb), Some(rb)) = (polygons_bbox(&sub.polys), polygons_bbox(ref_polys)) else {
        return 0.0;
    };
    if !bboxes_overlap(sb, rb) {
        return 0.0;
    }
    if let (Some((tris_a, area_a)), Some((tris_b, area_b))) = (
        sub.disjoint_triangulation.as_ref(),
        triangulate_disjoint_set(ref_polys),
    ) {
        return compute_triangulated_iou(tris_a, *area_a, &tris_b, area_b);
    }
    compute_polygons_iou_grid(&sub.polys, ref_polys)
}

fn single_polygon_area_centroid_simple(poly: &[[f64; 2]]) -> Option<(f64, [f64; 2])> {
    if poly.len() < 3 {
        return None;
    }
    let mut twice_area = 0.0;
    let mut cx_sum = 0.0;
    let mut cy_sum = 0.0;
    for i in 0..poly.len() {
        let a = poly[i];
        let b = poly[(i + 1) % poly.len()];
        let cross = a[0] * b[1] - b[0] * a[1];
        twice_area += cross;
        cx_sum += (a[0] + b[0]) * cross;
        cy_sum += (a[1] + b[1]) * cross;
    }
    if !twice_area.is_finite() || twice_area.abs() <= 1e-12 {
        return None;
    }
    let centroid = [cx_sum / (3.0 * twice_area), cy_sum / (3.0 * twice_area)];
    let [min_x, min_y, max_x, max_y] = bbox_of_points(poly);
    if !centroid[0].is_finite()
        || !centroid[1].is_finite()
        || centroid[0] < min_x - 1e-6
        || centroid[0] > max_x + 1e-6
        || centroid[1] < min_y - 1e-6
        || centroid[1] > max_y + 1e-6
    {
        return None;
    }
    Some((0.5 * twice_area.abs(), centroid))
}

fn grid_even_odd_centroid(polys: &[Vec<[f64; 2]>]) -> Option<[f64; 2]> {
    let [min_x, min_y, max_x, max_y] = polygons_bbox(polys)?;
    let width = max_x - min_x;
    let height = max_y - min_y;
    if !width.is_finite() || !height.is_finite() || width <= 1e-12 || height <= 1e-12 {
        return None;
    }
    let dx = width / (CENTROID_GRID_SAMPLES as f64);
    let dy = height / (CENTROID_GRID_SAMPLES as f64);
    let mut sum_x = 0.0;
    let mut sum_y = 0.0;
    let mut hits = 0usize;
    for iy in 0..CENTROID_GRID_SAMPLES {
        let y = min_y + ((iy as f64) + 0.5) * dy;
        for ix in 0..CENTROID_GRID_SAMPLES {
            let x = min_x + ((ix as f64) + 0.5) * dx;
            if polys.iter().any(|poly| point_in_polygon_even_odd([x, y], poly)) {
                sum_x += x;
                sum_y += y;
                hits += 1;
            }
        }
    }
    if hits > 0 {
        Some([sum_x / (hits as f64), sum_y / (hits as f64)])
    } else {
        None
    }
}

fn polygons_centroid_with_intersection_flag(
    polys: &[Vec<[f64; 2]>],
    any_self_intersection: bool,
) -> [f64; 2] {
    if !any_self_intersection {
        let mut weight_sum = 0.0;
        let mut wx = 0.0;
        let mut wy = 0.0;
        for poly in polys {
            if let Some((area, [cx, cy])) = single_polygon_area_centroid_simple(poly) {
                weight_sum += area;
                wx += area * cx;
                wy += area * cy;
            }
        }
        if weight_sum > 1e-12 {
            return [wx / weight_sum, wy / weight_sum];
        }
    }
    if let Some(centroid) = grid_even_odd_centroid(polys) {
        return centroid;
    }
    let mut sum_x = 0.0;
    let mut sum_y = 0.0;
    let mut count = 0usize;
    for poly in polys {
        for &[x, y] in poly {
            sum_x += x;
            sum_y += y;
            count += 1;
        }
    }
    if count == 0 {
        [0.0, 0.0]
    } else {
        [sum_x / count as f64, sum_y / count as f64]
    }
}

#[cfg(test)]
fn polygons_centroid(polys: &[Vec<[f64; 2]>]) -> [f64; 2] {
    let any_self_intersection = polys.iter().any(|poly| polygon_has_self_intersection(poly));
    polygons_centroid_with_intersection_flag(polys, any_self_intersection)
}

/// Precomputed geometric properties of a cleaned submission so self-intersection checks,
/// ear-clipping triangulation, union area, and centroid are computed once outside any DB lock.
#[derive(Debug, Clone)]
pub(crate) struct PreparedSubmission {
    pub(crate) polys: Vec<Vec<[f64; 2]>>,
    pub(crate) disjoint_triangulation: Option<(Vec<[[f64; 2]; 3]>, f64)>,
    pub(crate) any_self_intersection: bool,
    pub(crate) total_area: f64,
    pub(crate) centroid: [f64; 2],
}

/// Precompute submission geometry once before acquiring the global write transaction.
pub(crate) fn prepare_submission(polys: Vec<Vec<[f64; 2]>>) -> PreparedSubmission {
    let any_self_intersection = polys.iter().any(|poly| polygon_has_self_intersection(poly));
    let disjoint_triangulation = if any_self_intersection {
        None
    } else {
        triangulate_disjoint_set_simple(&polys)
    };
    let total_area = if let Some((_, area)) = disjoint_triangulation.as_ref() {
        *area
    } else if let Some(bb) = polygons_bbox(&polys) {
        grid_union_area(&polys, bb)
    } else {
        0.0
    };
    let centroid = polygons_centroid_with_intersection_flag(&polys, any_self_intersection);
    PreparedSubmission {
        polys,
        disjoint_triangulation,
        any_self_intersection,
        total_area,
        centroid,
    }
}

fn is_plausible_first_responder_prepared(sub: &PreparedSubmission, task_idx: i64) -> bool {
    if sub.any_self_intersection {
        return false;
    }
    if !(FIRST_RESPONDER_MIN_AREA_NORM..=FIRST_RESPONDER_MAX_AREA_NORM).contains(&sub.total_area) {
        return false;
    }
    let [sx, sy] = sub.centroid;
    let [tx, ty] = sample_target_center_norm(task_idx);
    let dist_target = ((sx - tx).powi(2) + (sy - ty).powi(2)).sqrt();
    dist_target <= FIRST_RESPONDER_MAX_CENTER_DIST
}

#[cfg(test)]
fn is_plausible_first_responder(polys: &[Vec<[f64; 2]>], task_idx: i64) -> bool {
    let prepared = prepare_submission(polys.to_vec());
    is_plausible_first_responder_prepared(&prepared, task_idx)
}

/// Snapshot of the reference state used to grade a task outside the global write lock.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum GradingReference {
    /// Explicit admin `/pd consensus <idx> <bool>` override (`false`, or `true` with no votes yet).
    ExplicitOverride(bool),
    /// Deterministic control task (`is_control_task(idx)`).
    Control,
    /// Standard task with existing crowd consensus polygons (or centroid-square fallback).
    CrowdReference(Vec<Vec<[f64; 2]>>),
    /// Standard task with no established crowd consensus yet (first responder candidate).
    FirstResponder,
}

fn load_crowd_consensus_polygons(
    store: &ProjectDiscoveryStore,
    bucket: &TaskVoteBucket,
    req_task_index: i64,
) -> Option<Vec<Vec<[f64; 2]>>> {
    if let Some(task) = store.tasks.get(&req_task_index) {
        if let Some(ref raw_json) = task.payload_json {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_json) {
                if let Some(poly_val) = val.get(CROWD_CONSENSUS_POLYGONS_KEY) {
                    if let Ok(raw_polys) =
                        serde_json::from_value::<Vec<Vec<[f64; 2]>>>(poly_val.clone())
                    {
                        if !raw_polys.is_empty() && raw_polys.len() <= MAX_POLYGONS_PER_SUBMISSION {
                            let cleaned: Option<Vec<Vec<[f64; 2]>>> = raw_polys
                                .iter()
                                .map(|poly| clean_single_polygon(poly))
                                .collect();
                            if let Some(polys) = cleaned {
                                return Some(polys);
                            }
                        }
                    }
                }
            }
        }
    }
    bucket
        .consensus_centroid
        .map(|[cx, cy]| vec![square_polygon(cx, cy, CONTROL_HALF_EXTENT)])
}

fn task_has_crowd_consensus(task: &ProjectDiscoveryTaskData) -> bool {
    task.payload_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .is_some_and(|v| v.get(CROWD_CONSENSUS_POLYGONS_KEY).is_some())
}

fn ensure_store_task_capacity(
    store: &mut ProjectDiscoveryStore,
    keep_idx: i64,
    allow_evicting_consensus: bool,
) -> bool {
    while store.tasks.len() >= MAX_CACHED_TASKS && !store.tasks.contains_key(&keep_idx) {
        let mut evict_idx = store
            .tasks
            .iter()
            .filter(|(&idx, task)| idx != keep_idx && !task_has_crowd_consensus(task))
            .map(|(&idx, _)| idx)
            .min();
        if evict_idx.is_none() && allow_evicting_consensus {
            evict_idx = store
                .tasks
                .keys()
                .copied()
                .filter(|&idx| idx != keep_idx)
                .min();
        }
        match evict_idx {
            Some(idx) => {
                store.tasks.remove(&idx);
            }
            None => return false,
        }
    }
    true
}

pub(crate) fn insert_bounded_store_task_if_absent(
    store: &mut ProjectDiscoveryStore,
    task_idx: i64,
    task: ProjectDiscoveryTaskData,
) {
    if store.tasks.contains_key(&task_idx) {
        return;
    }
    // Never evict an entry holding crowd consensus polygons merely to cache an un-voted task.
    let allow_evicting_consensus = task_has_crowd_consensus(&task);
    if !ensure_store_task_capacity(store, task_idx, allow_evicting_consensus) {
        return;
    }
    store.tasks.insert(task_idx, task);
}

fn save_crowd_consensus_polygons(
    store: &mut ProjectDiscoveryStore,
    req_task_index: i64,
    polys: &[Vec<[f64; 2]>],
) {
    ensure_store_task_capacity(store, req_task_index, true);
    let task = store
        .tasks
        .entry(req_task_index)
        .or_insert_with(|| build_sample_task(req_task_index, ACTIVE_PROJECT_ID, 10));
    let mut val = task
        .payload_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert(CROWD_CONSENSUS_POLYGONS_KEY.into(), serde_json::json!(polys));
        task.payload_json = Some(val.to_string());
    }
}

/// Record a vote in `bucket` with per-character deduplication and a bounded history cap
/// (`MAX_VOTE_SUBMISSIONS_PER_TASK`), evicting the oldest inaccurate entry before accurate ones.
/// Returns `true` when this vote adds a newly accurate character contribution to the bucket.
fn record_bucket_vote(
    bucket: &mut TaskVoteBucket,
    char_id: i64,
    centroid: [f64; 2],
    accurate: bool,
) -> bool {
    if let Some(existing) = bucket.submissions.iter_mut().find(|s| s.0 == char_id) {
        let was_accurate = existing.2;
        *existing = (char_id, centroid, accurate);
        return !was_accurate && accurate;
    }
    if bucket.submissions.len() >= MAX_VOTE_SUBMISSIONS_PER_TASK {
        let evict_pos = bucket
            .submissions
            .iter()
            .position(|s| !s.2)
            .unwrap_or(0);
        bucket.submissions.remove(evict_pos);
    }
    bucket.submissions.push((char_id, centroid, accurate));
    accurate
}

pub(crate) fn snapshot_grading_reference_parts(
    store: &ProjectDiscoveryStore,
    votes: &HashMap<i64, TaskVoteBucket>,
    req_task_index: i64,
) -> GradingReference {
    if let Some(&consensus) = store.task_consensus_by_index.get(&req_task_index) {
        let explicit_override = !consensus || !votes.contains_key(&req_task_index);
        if explicit_override {
            return GradingReference::ExplicitOverride(consensus);
        }
    }
    if is_control_task(req_task_index) {
        return GradingReference::Control;
    }
    if let Some(ref_polys) = votes
        .get(&req_task_index)
        .and_then(|b| load_crowd_consensus_polygons(store, b, req_task_index))
    {
        return GradingReference::CrowdReference(ref_polys);
    }
    GradingReference::FirstResponder
}

pub(crate) fn snapshot_grading_reference(
    snap: &WorldStateSnapshot,
    req_task_index: i64,
) -> GradingReference {
    snapshot_grading_reference_parts(
        &snap.seasons_and_campaigns.project_discovery_store,
        &snap.seasons_and_campaigns.project_discovery_votes,
        req_task_index,
    )
}

/// Evaluate a precomputed submission against `grading_ref` without touching or locking DB state.
pub(crate) fn evaluate_prepared_against_reference(
    sub: &PreparedSubmission,
    req_task_index: i64,
    grading_ref: &GradingReference,
) -> (f64, bool) {
    match grading_ref {
        GradingReference::ExplicitOverride(consensus) => {
            let sample_acc = if *consensus { 1.0 } else { 0.0 };
            (sample_acc, *consensus)
        }
        GradingReference::Control => {
            let ref_polys = vec![control_solution_polygon(req_task_index)];
            let iou = compute_prepared_iou(sub, &ref_polys);
            let accurate = iou >= CONTROL_IOU_ACCURACY_THRESHOLD;
            (iou, accurate)
        }
        GradingReference::CrowdReference(ref_polys) => {
            let iou = compute_prepared_iou(sub, ref_polys);
            let accurate = iou >= CONTROL_IOU_ACCURACY_THRESHOLD;
            (iou, accurate)
        }
        GradingReference::FirstResponder => {
            if is_plausible_first_responder_prepared(sub, req_task_index) {
                (1.0, true)
            } else {
                (0.0, false)
            }
        }
    }
}

/// Commit a precomputed grade directly into `votes` and `store` in place (zero map clones,
/// zero geometry computation inside the write transaction).
pub(crate) fn record_graded_submission(
    votes: &mut HashMap<i64, TaskVoteBucket>,
    store: &mut ProjectDiscoveryStore,
    char_id: i64,
    req_task_index: i64,
    sub: &PreparedSubmission,
    grading_ref: &GradingReference,
    grade: (f64, bool),
) -> (f64, bool) {
    match grading_ref {
        GradingReference::ExplicitOverride(consensus) => {
            let sample_acc = if *consensus { 1.0 } else { 0.0 };
            (sample_acc, *consensus)
        }
        GradingReference::Control => {
            let (iou, accurate) = grade;
            let bucket = votes.entry(req_task_index).or_default();
            record_bucket_vote(bucket, char_id, sub.centroid, accurate);
            (iou, accurate)
        }
        GradingReference::CrowdReference(_) => {
            let (iou, accurate) = grade;
            let bucket = votes.entry(req_task_index).or_default();
            let newly_accurate = record_bucket_vote(bucket, char_id, sub.centroid, accurate);
            if accurate {
                let acc_count = bucket.submissions.iter().filter(|s| s.2).count().max(1) as f64;
                if newly_accurate {
                    if let Some([cx, cy]) = bucket.consensus_centroid {
                        bucket.consensus_centroid = Some([
                            (cx * (acc_count - 1.0) + sub.centroid[0]) / acc_count,
                            (cy * (acc_count - 1.0) + sub.centroid[1]) / acc_count,
                        ]);
                    } else {
                        bucket.consensus_centroid = Some(sub.centroid);
                    }
                }
                if acc_count >= 2.0 {
                    store.task_consensus_by_index.insert(req_task_index, true);
                }
            }
            (iou, accurate)
        }
        GradingReference::FirstResponder => {
            let (_, plausible) = grade;
            let bucket = votes.entry(req_task_index).or_default();
            record_bucket_vote(bucket, char_id, sub.centroid, plausible);
            if plausible {
                bucket.consensus_centroid = Some(sub.centroid);
                save_crowd_consensus_polygons(store, req_task_index, &sub.polys);
                (1.0, true)
            } else {
                (0.0, false)
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn grade_and_record_classification_in_parts(
    votes: &mut HashMap<i64, TaskVoteBucket>,
    store: &mut ProjectDiscoveryStore,
    char_id: i64,
    req_task_index: i64,
    classification_arg: &PyRep,
) -> (f64, bool) {
    let grading_ref = snapshot_grading_reference_parts(store, votes, req_task_index);
    if let GradingReference::ExplicitOverride(consensus) = grading_ref {
        let sample_acc = if consensus { 1.0 } else { 0.0 };
        return (sample_acc, consensus);
    }
    let Some(submitted_polys) = extract_submission_polygons(classification_arg) else {
        return (0.0, false);
    };
    let prepared = prepare_submission(submitted_polys);
    let grade = evaluate_prepared_against_reference(&prepared, req_task_index, &grading_ref);
    record_graded_submission(
        votes,
        store,
        char_id,
        req_task_index,
        &prepared,
        &grading_ref,
        grade,
    )
}

/// Evaluate accuracy of a player's gate polygon submission via 2D polygon IoU against
/// `control_solution` (for control tasks) or persisted multi-player crowd consensus polygons
/// (for standard tasks). Coordinate-free/malformed inputs return `(0.0, false)` unless an
/// explicit admin `/pd consensus` override was seeded without prior votes.
#[cfg(test)]
pub fn grade_and_record_classification(
    snap: &mut WorldStateSnapshot,
    store: &mut ProjectDiscoveryStore,
    char_id: i64,
    req_task_index: i64,
    classification_arg: &PyRep,
) -> (f64, bool) {
    grade_and_record_classification_in_parts(
        &mut snap.seasons_and_campaigns.project_discovery_votes,
        store,
        char_id,
        req_task_index,
        classification_arg,
    )
}

#[cfg(test)]
#[path = "project_discovery_ops_edges_tests.rs"]
mod project_discovery_ops_edges_tests;
