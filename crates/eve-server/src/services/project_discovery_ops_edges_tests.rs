//! Behavioral edge-case unit tests for `services::project_discovery_ops`.

#![forbid(unsafe_code)]

use super::*;
use crate::services::project_discovery::ProjectDiscoveryStore;
use eve_db::WorldRepository;
use eve_proto::PyRep;

#[test]
fn sample_uuid_and_target_center_are_deterministic_and_in_bounds() {
    let mut uuids = std::collections::HashSet::new();
    for idx in [-5, -1, 0, 1, 2, 5, 10, 100] {
        let u = sample_uuid_for_index(idx);
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        assert!(matches!(&u[19..20], "8" | "9" | "a" | "b"));
        assert_eq!(u, sample_uuid_for_index(idx));
        uuids.insert(u);

        let [nx, ny] = sample_target_center_norm(idx);
        assert!((0.15..0.85).contains(&nx), "nx out of bounds: {nx}");
        assert!((0.15..0.85).contains(&ny), "ny out of bounds: {ny}");
    }
    assert_eq!(sample_uuid_for_index(-5), sample_uuid_for_index(5));
    assert_eq!(sample_uuid_for_index(-1), sample_uuid_for_index(1));
    assert_eq!(uuids.len(), 6);

    // Every curated offline panel (1..=25) must have a unique UUIDv4, >= 2 clusters, and valid
    // non-self-intersecting ground-truth gate polygons within canvas bounds.
    let mut catalog_uuids = std::collections::HashSet::new();
    for idx in 1..=(dataset::OFFLINE_FLOW_CYTOMETRY_DATASET.len() as i64) {
        let sample = dataset::offline_dataset_sample(idx);
        assert!(catalog_uuids.insert(sample.sample_uuid), "duplicate UUID at slot {idx}");
        assert!(sample.clusters.len() >= 2, "slot {idx} needs >= 2 clusters");
        let polys = dataset_reference_polygons(idx);
        assert!(!polys.is_empty(), "slot {idx} missing ground truth polygons");
        let prep = prepare_submission(polys.clone());
        assert!(!prep.any_self_intersection, "slot {idx} ground truth self-intersects");
        assert!(prep.disjoint_triangulation.is_some(), "slot {idx} triangulation failed");
        assert!(prep.total_area > 0.01 && prep.total_area < 0.25, "slot {idx} area={}", prep.total_area);
    }
}

#[test]
fn build_sample_task_and_training_task_cover_control_standard_and_tutorial_slots() {
    let ctrl = build_sample_task(10, ACTIVE_PROJECT_ID, 25);
    assert_eq!(ctrl.task_id, "task_10");
    assert_eq!(ctrl.task_type.as_deref(), Some("control"));
    let ctrl_json: serde_json::Value =
        serde_json::from_str(ctrl.payload_json.as_deref().unwrap()).unwrap();
    assert!(ctrl_json.get("control_solution").is_some());
    assert_eq!(ctrl_json["dataset_source"], dataset::OFFLINE_DATASET_SOURCE);
    assert_eq!(ctrl_json["offline_mock_dataset"], true);
    assert!(
        ctrl_json["assets"]["image_url"]
            .as_str()
            .is_some_and(|u| u.starts_with(dataset::OFFLINE_URI_PREFIX) && u.ends_with(".png")),
        "assets.image_url must use offline URI: {:?}",
        ctrl_json["assets"]["image_url"]
    );
    assert!(
        ctrl_json["assets"]["thumbnail_url"]
            .as_str()
            .is_some_and(|u| u.starts_with(dataset::OFFLINE_URI_PREFIX) && u.ends_with("_thumb.png"))
    );
    assert_eq!(ctrl_json["clusters"].as_array().unwrap().len(), 2);

    let std_task = build_sample_task(11, "custom-proj", 12);
    assert_eq!(std_task.task_type.as_deref(), Some("standard"));
    let std_json: serde_json::Value =
        serde_json::from_str(std_task.payload_json.as_deref().unwrap()).unwrap();
    assert!(std_json.get("control_solution").is_none());
    assert_eq!(std_json["dataset_source"], dataset::OFFLINE_DATASET_SOURCE);

    // Authentic V24 tutorial UUIDs for slots 1..=5 with offline training URIs, curated fallback for 6+
    for slot in 1..=5 {
        let rep = build_training_task_response(slot, 2);
        match rep {
            PyRep::KeyVal(entries) => {
                let tid = entries
                    .iter()
                    .find(|(k, _)| *k == "task_id")
                    .and_then(|(_, v)| v.as_str())
                    .unwrap();
                assert_eq!(tid, V24_TRAINING_SAMPLES[(slot - 1) as usize].sample_uuid);
                let url = entries
                    .iter()
                    .find(|(k, _)| *k == "url")
                    .and_then(|(_, v)| v.as_str())
                    .unwrap();
                assert!(url.starts_with(dataset::OFFLINE_URI_PREFIX));
                let level = entries
                    .iter()
                    .find(|(k, _)| *k == "level")
                    .and_then(|(_, v)| v.as_i64());
                assert_eq!(level, Some(2));
            }
            other => panic!("expected KeyVal, got {other:?}"),
        }
    }

    let fallback_rep = build_training_task_response(6, 1);
    if let PyRep::KeyVal(entries) = fallback_rep {
        let tid = entries
            .iter()
            .find(|(k, _)| *k == "task_id")
            .and_then(|(_, v)| v.as_str())
            .unwrap();
        assert_eq!(tid, training_sample_uuid(6));
        assert_ne!(tid, sample_uuid_for_index(10_006));
    } else {
        panic!("expected KeyVal");
    }
}

#[test]
fn grade_classification_handles_consensus_overrides_explicit_flags_and_payload_shapes() {
    let repo = WorldRepository::with_demo_seed();

    repo.with_mut_snapshot(|snap| {
        let mut store = ProjectDiscoveryStore::default();

        // 1. Persisted task_consensus_by_index override short-circuits immediately
        store.task_consensus_by_index.insert(7, true);
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 1, 7, &PyRep::None),
            (1.0, true)
        );
        store.task_consensus_by_index.insert(8, false);
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 1, 8, &PyRep::None),
            (0.0, false)
        );

        // 2. Coord-free, <3-vertex, degenerate, non-finite, and spoof-flag-only payloads return (0.0, false)
        for bad_arg in [
            PyRep::String("false".into()),
            PyRep::String("INVALID".into()),
            PyRep::String("accurate".into()),
            PyRep::Dict(vec![(PyRep::String("accurate".into()), PyRep::Bool(true))]),
            PyRep::keyval([("consensus", PyRep::Bool(true))]),
            PyRep::String(r#"{"is_accurate": true, "points": [[0.5, 0.5], [0.6, 0.6]]}"#.into()),
            PyRep::Object {
                type_name: "util.KeyVal".into(),
                args: Box::new(PyRep::keyval([("is_accurate", PyRep::Bool(true))])),
            },
            PyRep::List(vec![
                PyRep::List(vec![PyRep::Real(0.5), PyRep::Real(0.5)]),
                PyRep::List(vec![PyRep::Real(0.6), PyRep::Real(0.5)]),
                PyRep::List(vec![PyRep::Real(0.7), PyRep::Real(0.5)]),
            ]),
            PyRep::List(vec![
                PyRep::List(vec![PyRep::Real(f64::NAN), PyRep::Real(0.5)]),
                PyRep::List(vec![PyRep::Real(0.6), PyRep::Real(0.5)]),
                PyRep::List(vec![PyRep::Real(0.5), PyRep::Real(0.6)]),
            ]),
        ] {
            assert_eq!(
                grade_and_record_classification(snap, &mut store, 1, 10, &bad_arg),
                (0.0, false),
                "unexpected pass for {bad_arg:?}"
            );
        }

        // 3. Control task (idx % 5 == 0): exact polygon IoU against curated offline gate,
        // bounding box partial match, concave L-shape IoU math, boundary thresholds, spoof resistance
        let ctrl10 = control_solution_polygon(10);
        let [tx, ty] = sample_target_center_norm(10);
        let box_poly = |cx: f64, cy: f64, half: f64| {
            PyRep::List(vec![
                PyRep::List(vec![PyRep::Real(cx - half), PyRep::Real(cy - half)]),
                PyRep::List(vec![PyRep::Real(cx + half), PyRep::Real(cy - half)]),
                PyRep::List(vec![PyRep::Real(cx + half), PyRep::Real(cy + half)]),
                PyRep::List(vec![PyRep::Real(cx - half), PyRep::Real(cy + half)]),
            ])
        };
        let pts_to_list = |pts: &[[f64; 2]]| -> PyRep {
            PyRep::List(
                pts.iter()
                    .map(|&[px, py]| PyRep::List(vec![PyRep::Real(px), PyRep::Real(py)]))
                    .collect(),
            )
        };

        // Exact curated control polygon (with spoofed accurate=false key ignored) -> IoU 1.0
        let exact_spoof_false = PyRep::Dict(vec![
            (PyRep::String("accurate".into()), PyRep::Bool(false)),
            (PyRep::String("is_accurate".into()), PyRep::Bool(false)),
            (PyRep::String("consensus".into()), PyRep::Bool(false)),
            (PyRep::String("polygons".into()), PyRep::List(vec![pts_to_list(&ctrl10)])),
        ]);
        let (acc_exact, ok_exact) =
            grade_and_record_classification(snap, &mut store, 101, 10, &exact_spoof_false);
        assert!(ok_exact);
        assert!((acc_exact - 1.0).abs() < 1e-9, "expected IoU 1.0, got {acc_exact}");

        // Unnormalized pixel-space (>1.05) polygon is rejected instead of guessed/divided by 512 (PVE-163)
        let px_poly = PyRep::Tuple(vec![
            PyRep::Tuple(vec![
                PyRep::Integer(((tx - 0.12) * 512.0).round() as i64),
                PyRep::Real((ty - 0.12) * 512.0),
            ]),
            PyRep::Tuple(vec![
                PyRep::Integer(((tx + 0.12) * 512.0).round() as i64),
                PyRep::Real((ty - 0.12) * 512.0),
            ]),
            PyRep::Tuple(vec![
                PyRep::Integer(((tx + 0.12) * 512.0).round() as i64),
                PyRep::Real((ty + 0.12) * 512.0),
            ]),
            PyRep::Tuple(vec![
                PyRep::Integer(((tx - 0.12) * 512.0).round() as i64),
                PyRep::Real((ty + 0.12) * 512.0),
            ]),
        ]);
        assert!(extract_submission_polygons(&px_poly).is_none());
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 102, 10, &px_poly),
            (0.0, false)
        );
        // Authentic V24 client payload (`{'skip': False, 'polygons': [{'vertices': [...]}]}`) + integer 0/1 normalized corners
        let v24_exact = PyRep::Dict(vec![
            (PyRep::String("skip".into()), PyRep::Bool(false)),
            (
                PyRep::String("polygons".into()),
                PyRep::List(vec![PyRep::Dict(vec![(
                    PyRep::String("vertices".into()),
                    pts_to_list(&ctrl10),
                )])]),
            ),
        ]);
        let (acc_v24, ok_v24) =
            grade_and_record_classification(snap, &mut store, 102, 10, &v24_exact);
        assert!(ok_v24 && (acc_v24 - 1.0).abs() < 1e-9, "expected V24 IoU 1.0, got {acc_v24}");
        let int_unit_tri = PyRep::List(vec![
            PyRep::Tuple(vec![PyRep::Integer(0), PyRep::Integer(0)]),
            PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Integer(0)]),
            PyRep::Tuple(vec![PyRep::Integer(0), PyRep::Integer(1)]),
        ]);
        assert!(extract_submission_polygons(&int_unit_tri).is_some());

        // Concave L-shape covering 3 quadrants of unit square has exact analytical IoU 0.75
        let unit_sq = square_polygon(tx, ty, 0.12);
        let concave_l_pts = vec![
            [tx - 0.12, ty - 0.12],
            [tx + 0.12, ty - 0.12],
            [tx + 0.12, ty],
            [tx, ty],
            [tx, ty + 0.12],
            [tx - 0.12, ty + 0.12],
        ];
        assert!((compute_polygons_iou(&[concave_l_pts], &[unit_sq]) - 0.75).abs() < 1e-9);
        // Concave L-shape also scores partial IoU >= 0.35 against curated control_solution(10)
        let concave_l = PyRep::List(vec![
            PyRep::List(vec![PyRep::Real(tx - 0.12), PyRep::Real(ty - 0.12)]),
            PyRep::List(vec![PyRep::Real(tx + 0.12), PyRep::Real(ty - 0.12)]),
            PyRep::List(vec![PyRep::Real(tx + 0.12), PyRep::Real(ty)]),
            PyRep::List(vec![PyRep::Real(tx), PyRep::Real(ty)]),
            PyRep::List(vec![PyRep::Real(tx), PyRep::Real(ty + 0.12)]),
            PyRep::List(vec![PyRep::Real(tx - 0.12), PyRep::Real(ty + 0.12)]),
        ]);
        let (acc_l, ok_l) =
            grade_and_record_classification(snap, &mut store, 103, 10, &concave_l);
        assert!(ok_l && acc_l >= CONTROL_IOU_ACCURACY_THRESHOLD && acc_l < 0.85, "got {acc_l}");

        // Pass boundary: 0.15 x 0.15 centered square inside curated gate -> IoU = 0.0225 / 0.04095 >= 0.35
        let (acc_pass_b, ok_pass_b) = grade_and_record_classification(
            snap,
            &mut store,
            104,
            10,
            &box_poly(tx, ty, 0.075),
        );
        assert!(ok_pass_b);
        assert!(acc_pass_b >= CONTROL_IOU_ACCURACY_THRESHOLD && acc_pass_b < 0.80, "got {acc_pass_b}");

        // Fail boundary: 0.24 x 0.24 shifted by 0.16 -> IoU < 0.35
        let (acc_fail_b, ok_fail_b) = grade_and_record_classification(
            snap,
            &mut store,
            105,
            10,
            &box_poly(tx + 0.16, ty, 0.12),
        );
        assert!(!ok_fail_b);
        assert!(acc_fail_b < CONTROL_IOU_ACCURACY_THRESHOLD, "got {acc_fail_b}");

        // Valid inside-canvas disjoint polygon with spoofed accurate=true fails IoU == 0.0
        let far_spoof = PyRep::Dict(vec![
            (PyRep::String("accurate".into()), PyRep::Bool(true)),
            (PyRep::String("polygons".into()), PyRep::List(vec![box_poly(0.05, 0.05, 0.04)])),
        ]);
        let (acc_miss, ok_miss) =
            grade_and_record_classification(snap, &mut store, 106, 10, &far_spoof);
        assert!(!ok_miss && acc_miss == 0.0);

        // Out-of-canvas spoof polygon is rejected at extraction (`None`) and graded (0.0, false)
        let oob_spoof = PyRep::Dict(vec![
            (PyRep::String("accurate".into()), PyRep::Bool(true)),
            (PyRep::String("polygons".into()), PyRep::List(vec![box_poly(1.25, 1.25, 0.12)])),
        ]);
        assert!(extract_submission_polygons(&oob_spoof).is_none());
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 106_001, 10, &oob_spoof),
            (0.0, false)
        );

        // Full-canvas cheat box [0..1]^2 fails IoU = 0.0576 < 0.35
        let (acc_giant, ok_giant) = grade_and_record_classification(
            snap,
            &mut store,
            107,
            10,
            &box_poly(0.5, 0.5, 0.5),
        );
        assert!(!ok_giant && acc_giant < 0.1);

        // Empty list returns (0.0, false) — never (1.0, true)
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 108, 10, &PyRep::List(vec![])),
            (0.0, false)
        );

        // Overlapping duplicate gates use single-shared-grid fallback and remain <= 1.0
        let ctrl_poly = control_solution_polygon(10);
        let dup_iou = compute_polygons_iou(&[ctrl_poly.clone(), ctrl_poly.clone()], &[ctrl_poly.clone()]);
        assert!((0.95..=1.0).contains(&dup_iou), "got {dup_iou}");

        // F-01 regression: 3-polygon pixel bounding-box aliasing exploit rejected at extraction AND
        // single-shared-grid direct compute_polygons_iou_grid resists unbounded disparate boxes
        let f01_exploit = PyRep::List(vec![
            PyRep::List(vec![
                PyRep::List(vec![PyRep::Real(25.6), PyRep::Real(25.6)]),
                PyRep::List(vec![PyRep::Real(460.8), PyRep::Real(25.6)]),
                PyRep::List(vec![PyRep::Real(460.8), PyRep::Real(460.8)]),
                PyRep::List(vec![PyRep::Real(25.6), PyRep::Real(460.8)]),
            ]),
            PyRep::List(vec![
                PyRep::List(vec![PyRep::Real(0.0), PyRep::Real(0.0)]),
                PyRep::List(vec![PyRep::Real(2359.296), PyRep::Real(0.0)]),
                PyRep::List(vec![PyRep::Real(256.0), PyRep::Real(256.0)]),
            ]),
            PyRep::List(vec![
                PyRep::List(vec![PyRep::Real(5.12), PyRep::Real(163_072.0)]),
                PyRep::List(vec![PyRep::Real(10.24), PyRep::Real(163_072.0)]),
                PyRep::List(vec![PyRep::Real(10.24), PyRep::Real(163_840.0)]),
                PyRep::List(vec![PyRep::Real(5.12), PyRep::Real(163_840.0)]),
            ]),
        ]);
        assert!(extract_submission_polygons(&f01_exploit).is_none());
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 109, 10, &f01_exploit),
            (0.0, false)
        );
        let grid_direct = compute_polygons_iou_grid(
            &[
                vec![[0.05, 0.05], [0.90, 0.05], [0.90, 0.90], [0.05, 0.90]],
                vec![[0.0, 0.0], [4.608, 0.0], [0.5, 0.5]],
                vec![[0.01, 318.5], [0.02, 318.5], [0.02, 320.0], [0.01, 320.0]],
            ],
            &[ctrl_poly.clone()],
        );
        assert!(grid_direct < 0.01, "single shared grid must prevent aliasing IoU=1.0, got {grid_direct}");

        // F-02 regression: 6-vertex CCW double-wound triangle cannot pass via ear-clipping double-count
        let ox = tx - 0.12;
        let oy = ty - 0.12;
        let double_wound_pts = vec![
            [ox + 0.04, oy + 0.04],
            [ox + 0.20, oy + 0.04],
            [ox + 0.04, oy + 0.22],
            [ox + 0.0405, oy + 0.039],
            [ox + 0.201, oy + 0.04],
            [ox + 0.039, oy + 0.222],
        ];
        assert!(polygon_has_self_intersection(&double_wound_pts));
        assert!(ear_clip_triangulate(&double_wound_pts).is_none());
        let double_wound_iou = compute_polygons_iou(&[double_wound_pts.clone()], &[ctrl_poly.clone()]);
        assert!(double_wound_iou < CONTROL_IOU_ACCURACY_THRESHOLD, "got {double_wound_iou}");
        let double_wound_rep = PyRep::List(vec![PyRep::List(
            double_wound_pts
                .iter()
                .map(|&[px, py]| PyRep::List(vec![PyRep::Real(px), PyRep::Real(py)]))
                .collect(),
        )]);
        let (dw_acc, dw_ok) =
            grade_and_record_classification(snap, &mut store, 110, 10, &double_wound_rep);
        assert!(!dw_ok && dw_acc < CONTROL_IOU_ACCURACY_THRESHOLD, "got ({dw_acc}, {dw_ok})");

        // R2 F-01 counterexamples: near-boundary crossing (v5.x = 0.612 - 4e-11) and 2e-6 x 2e-6 X-crossing
        // previously slipped through segments_intersect's dead zone; both must fail ear-clipping & IoU < 0.35.
        let r2_c1 = vec![
            [0.61, 0.45],
            [0.78, 0.45],
            [0.612, 0.62],
            [0.612, 0.452],
            [0.775, 0.452],
            [0.61199999996, 0.615],
        ];
        let r2_c2 = vec![
            [0.61, 0.45],
            [0.78, 0.45],
            [0.61, 0.62],
            [0.610999, 0.53],
            [0.611001, 0.53],
            [0.612, 0.452],
            [0.775, 0.452],
            [0.612, 0.615],
            [0.611, 0.530001],
            [0.611, 0.529999],
        ];
        for (uid, pts) in [(110_001_i64, r2_c1), (110_002_i64, r2_c2)] {
            assert!(polygon_has_self_intersection(&pts));
            assert!(ear_clip_triangulate(&pts).is_none());
            let iou = compute_polygons_iou(std::slice::from_ref(&pts), &[ctrl_poly.clone()]);
            assert!(iou < CONTROL_IOU_ACCURACY_THRESHOLD, "got {iou} for uid {uid}");
            let rep = polygons_to_pyrep(std::slice::from_ref(&pts));
            let (acc, ok) = grade_and_record_classification(snap, &mut store, uid, 10, &rep);
            assert!(!ok && acc < CONTROL_IOU_ACCURACY_THRESHOLD, "got ({acc}, {ok})");
        }

        // Collinear overlapping non-adjacent edge & adjacent 180-degree hairpin overlap both detected
        let collinear_overlap = vec![
            [0.61, 0.45],
            [0.78, 0.45],
            [0.78, 0.55],
            [0.70, 0.45],
            [0.64, 0.45],
            [0.61, 0.55],
        ];
        assert!(polygon_has_self_intersection(&collinear_overlap));
        assert!(ear_clip_triangulate(&collinear_overlap).is_none());
        let hairpin_overlap = vec![
            [0.61, 0.45],
            [0.75, 0.45],
            [0.65, 0.45],
            [0.65, 0.58],
            [0.61, 0.58],
        ];
        assert!(polygon_has_self_intersection(&hairpin_overlap));
        assert!(ear_clip_triangulate(&hairpin_overlap).is_none());

        // Symmetric zero-area bowtie is rejected as degenerate
        let zero_bowtie = PyRep::List(vec![PyRep::List(vec![
            PyRep::List(vec![PyRep::Real(0.2), PyRep::Real(0.2)]),
            PyRep::List(vec![PyRep::Real(0.4), PyRep::Real(0.4)]),
            PyRep::List(vec![PyRep::Real(0.4), PyRep::Real(0.2)]),
            PyRep::List(vec![PyRep::Real(0.2), PyRep::Real(0.4)]),
        ])]);
        assert!(extract_submission_polygons(&zero_bowtie).is_none());

        // R2 P2 #1: asymmetric self-intersecting bowtie cannot extrapolate centroid outside its bbox
        // and self-intersection fails standard task grading outright (0.0, false).
        let asym_bowtie = vec![
            [0.01, 0.01],
            [0.15, 0.01],
            [0.01, 0.148],
            [0.1499, 0.148],
        ];
        assert!(extract_submission_polygons(&polygons_to_pyrep(std::slice::from_ref(&asym_bowtie))).is_some());
        let asym_centroid = polygons_centroid(std::slice::from_ref(&asym_bowtie));
        assert!(
            (0.01..=0.15).contains(&asym_centroid[0]) && (0.01..=0.15).contains(&asym_centroid[1]),
            "bowtie centroid escaped bbox: {asym_centroid:?}"
        );
        assert_eq!(
            grade_and_record_classification(
                snap,
                &mut store,
                110_003,
                3,
                &polygons_to_pyrep(&[asym_bowtie]),
            ),
            (0.0, false)
        );

        // R2 P2 #2: total vertex count across multi-polygon submission is bounded at <= MAX_TOTAL_VERTICES_PER_SUBMISSION
        let mk_200gon = |cx: f64, cy: f64| -> Vec<[f64; 2]> {
            (0..200)
                .map(|k| {
                    let a = (k as f64 / 200.0) * std::f64::consts::TAU;
                    [cx + 0.02 * a.cos(), cy + 0.02 * a.sin()]
                })
                .collect()
        };
        let too_many_verts = polygons_to_pyrep(&[
            mk_200gon(0.2, 0.2),
            mk_200gon(0.5, 0.5),
            mk_200gon(0.8, 0.8),
        ]);
        assert!(extract_submission_polygons(&too_many_verts).is_none());

        // P2 #1: direct Rust CW 3-vertex triangle matches CCW twin with IoU == 1.0
        let cw_tri = vec![[ox, oy], [ox, oy + 0.24], [ox + 0.24, oy]];
        let ccw_tri = vec![[ox, oy], [ox + 0.24, oy], [ox, oy + 0.24]];
        assert!((compute_polygons_iou(&[cw_tri], &[ccw_tri]) - 1.0).abs() < 1e-6);

        // 4. Standard task (idx % 5 != 0): strict curated ground truth + multi-player IoU consensus
        let std_idx = 13;
        let gt13 = dataset_reference_polygons(std_idx);
        let [sx, sy] = sample_target_center_norm(std_idx);

        // Anti-farming check: first submitter CANNOT earn (1.0, true) on a standard task using an
        // arbitrary plausible-area box ([0.4..0.6] center box, tiny 0.03x0.03 box, or off-target gate).
        let (center_acc, center_ok) =
            grade_and_record_classification(snap, &mut store, 200_001, std_idx, &box_poly(0.5, 0.5, 0.1));
        assert!(
            !center_ok && center_acc < STANDARD_IOU_ACCURACY_THRESHOLD,
            "generic center box must fail standard grading, got ({center_acc}, {center_ok})"
        );
        let far_box = box_poly(if sx < 0.5 { 0.88 } else { 0.12 }, if sy < 0.5 { 0.88 } else { 0.12 }, 0.06);
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 200_003, std_idx, &far_box),
            (0.0, false)
        );
        let (tiny_acc, tiny_ok) =
            grade_and_record_classification(snap, &mut store, 200_002, std_idx, &box_poly(sx, sy, 0.015));
        assert!(!tiny_ok && tiny_acc < STANDARD_IOU_ACCURACY_THRESHOLD, "got ({tiny_acc}, {tiny_ok})");
        assert!(!store.task_consensus_by_index.contains_key(&std_idx));

        // Exact curated polygon on first responder yields (1.0, true), but 1 vote does NOT lock consensus yet.
        let json_poly = serde_json::json!({ "polygons": gt13 }).to_string();
        let (a1, ok1) = grade_and_record_classification(
            snap,
            &mut store,
            201,
            std_idx,
            &PyRep::String(json_poly),
        );
        assert!(ok1 && (a1 - 1.0).abs() < 1e-9, "got ({a1}, {ok1})");
        assert!(!store.task_consensus_by_index.contains_key(&std_idx));

        // Second responder inside-canvas disjoint -> disagrees -> (0.0, false)
        let (a2, ok2) = grade_and_record_classification(
            snap,
            &mut store,
            202,
            std_idx,
            &box_poly(0.05, 0.05, 0.04),
        );
        assert!(!ok2 && a2 == 0.0);

        // Third responder submits approximate 0.20x0.20 box covering curated gate -> real IoU (< 1.0),
        // reaches 2nd accurate character -> locks task_consensus_by_index and persists Pilot 1's exact gt13
        // (highest-accuracy agreeing candidate) rather than Pilot 3's lower-IoU box.
        let (a3, ok3) = grade_and_record_classification(
            snap,
            &mut store,
            203,
            std_idx,
            &box_poly(sx, sy, 0.10),
        );
        assert!(ok3 && a3 >= STANDARD_IOU_ACCURACY_THRESHOLD && a3 < 1.0, "got ({a3}, {ok3})");
        assert_eq!(store.task_consensus_by_index.get(&std_idx), Some(&true));
        assert_eq!(load_crowd_consensus_polygons(&store, std_idx), Some(gt13));

        // Fourth responder discordant MUST still fail IoU grading (no cached consensus bypass)
        let (a4, ok4) = grade_and_record_classification(
            snap,
            &mut store,
            204,
            std_idx,
            &box_poly(0.05, 0.05, 0.04),
        );
        assert!(!ok4 && a4 == 0.0);

        // 5. First responder implausible (out of canvas bounds, full-canvas, or vertex-clustered cheat) -> rejected
        let (bad_first_acc, bad_first_ok) = grade_and_record_classification(
            snap,
            &mut store,
            301,
            14,
            &box_poly(1.3, 1.3, 0.1),
        );
        assert!(!bad_first_ok && bad_first_acc == 0.0);
        let (giant_acc, giant_ok) = grade_and_record_classification(
            snap,
            &mut store,
            301_001,
            14,
            &box_poly(0.5, 0.5, 0.5),
        );
        assert!(!giant_ok && giant_acc < 0.15);
        assert!(snap
            .seasons_and_campaigns
            .project_discovery_votes
            .get(&14)
            .is_none_or(|b| b.consensus_centroid.is_none()));

        // P2 #2 regression: clustering 80 vertices near sample_target_center_norm(3)
        // via a hairline needle cannot pull area-weighted polygons_centroid away from [0.01..0.25]^2
        let [t3x, t3y] = sample_target_center_norm(3);
        let mut cheat_pts = vec![
            [0.01, 0.01],
            [0.25, 0.01],
            [0.25, 0.25],
            [0.082, 0.25],
            [t3x + 0.002, t3y - 0.002],
        ];
        for k in 0..80 {
            let ang = -std::f64::consts::FRAC_PI_4 + (k as f64 / 79.0) * std::f64::consts::PI;
            cheat_pts.push([t3x + 0.003 * ang.cos(), t3y + 0.003 * ang.sin()]);
        }
        cheat_pts.push([t3x - 0.002, t3y + 0.002]);
        cheat_pts.push([0.080, 0.25]);
        cheat_pts.push([0.01, 0.25]);
        let cheat_centroid = polygons_centroid(std::slice::from_ref(&cheat_pts));
        assert!(cheat_centroid[0] < 0.20 && cheat_centroid[1] < 0.20, "got {cheat_centroid:?}");
        let (cheat_acc, cheat_ok) = grade_and_record_classification(
            snap,
            &mut store,
            301_002,
            3,
            &polygons_to_pyrep(&[cheat_pts]),
        );
        assert!(
            !cheat_ok && cheat_acc < 0.05,
            "vertex-density hairline needle must fail standard IoU grading (got {cheat_acc}, {cheat_ok})"
        );

        // P2 #3 regression: save_crowd_consensus_polygons bounds store.tasks at <= MAX_CACHED_TASKS
        for idx in 1000..1080 {
            save_crowd_consensus_polygons(&mut store, idx, std::slice::from_ref(&ctrl_poly));
        }
        assert!(store.tasks.len() <= MAX_CACHED_TASKS, "len={}", store.tasks.len());

        // 6. Standard task with None payload -> (0.0, false)
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 302, 16, &PyRep::None),
            (0.0, false)
        );
    });
}

#[test]
fn pve_103_malformed_submission_cannot_rubber_stamp_after_crowd_consensus() {
    let repo = WorldRepository::with_demo_seed();
    repo.with_mut_snapshot(|snap| {
        let mut store = ProjectDiscoveryStore::default();
        let std_idx = 21;
        let good = polygons_to_pyrep(&dataset_reference_polygons(std_idx));

        // Two distinct accurate players establish crowd consensus (sets task_consensus_by_index = true).
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 501, std_idx, &good),
            (1.0, true)
        );
        let (acc2, ok2) = grade_and_record_classification(snap, &mut store, 502, std_idx, &good);
        assert!(ok2 && (acc2 - 1.0).abs() < 1e-9);
        assert_eq!(store.task_consensus_by_index.get(&std_idx), Some(&true));
        assert!(snap
            .seasons_and_campaigns
            .project_discovery_votes
            .contains_key(&std_idx));

        // Malformed / unparseable payloads MUST return (0.0, false), never (1.0, true).
        for bad in [
            PyRep::None,
            PyRep::String("".into()),
            PyRep::String("{corrupt".into()),
            PyRep::Dict(vec![(PyRep::String("accurate".into()), PyRep::Bool(true))]),
            PyRep::List(vec![]),
        ] {
            assert_eq!(
                grade_and_record_classification(snap, &mut store, 503, std_idx, &bad),
                (0.0, false),
                "malformed payload {bad:?} must not rubber-stamp after player consensus"
            );
        }

        // Explicit admin override without prior votes still returns (1.0, true) / (0.0, false).
        store.task_consensus_by_index.insert(22, true);
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 504, 22, &PyRep::None),
            (1.0, true)
        );
        store.task_consensus_by_index.insert(23, false);
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 505, 23, &good),
            (0.0, false)
        );
    });
}

#[test]
fn pve_104_unvoted_cache_inserts_preserve_crowd_consensus_and_eviction_blocks_first_responder() {
    let repo = WorldRepository::with_demo_seed();
    repo.with_mut_snapshot(|snap| {
        let mut store = ProjectDiscoveryStore::default();
        let target_idx = 201;
        let gt_201 = dataset_reference_polygons(target_idx);
        let gt_rep = polygons_to_pyrep(&gt_201);
        // Two distinct accurate submitters reach quorum and persist crowd_consensus_polygons.
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 601, target_idx, &gt_rep),
            (1.0, true)
        );
        assert!(
            load_crowd_consensus_polygons(&store, target_idx).is_none(),
            "single submitter must not lock crowd_consensus_polygons alone"
        );
        let (acc_q2, ok_q2) =
            grade_and_record_classification(snap, &mut store, 602, target_idx, &gt_rep);
        assert!(ok_q2 && (acc_q2 - 1.0).abs() < 1e-9);

        // Fill remaining MAX_CACHED_TASKS - 1 slots with distinct crowd-consensus tasks.
        for offset in 1..(MAX_CACHED_TASKS as i64) {
            let idx = target_idx + offset;
            let [cx, cy] = sample_target_center_norm(idx);
            save_crowd_consensus_polygons(&mut store, idx, &[square_polygon(cx, cy, 0.12)]);
        }
        assert_eq!(store.tasks.len(), MAX_CACHED_TASKS);
        assert!(store.tasks.contains_key(&target_idx));

        // Caching 30 new un-voted tasks MUST NOT evict any task holding crowd consensus polygons.
        for unvoted_idx in 500..530 {
            let fresh = build_sample_task(unvoted_idx, ACTIVE_PROJECT_ID, 10);
            insert_bounded_store_task_if_absent(&mut store, unvoted_idx, fresh);
        }
        assert_eq!(store.tasks.len(), MAX_CACHED_TASKS);
        assert!(
            store.tasks.contains_key(&target_idx),
            "un-voted cache inserts must not evict crowd consensus task"
        );
        assert_eq!(
            load_crowd_consensus_polygons(&store, target_idx),
            Some(gt_201),
            "exact consensus polygon must survive un-voted cache churn"
        );

        // Even if >MAX_CACHED_TASKS distinct consensus tasks force eviction of task 201 from store.tasks,
        // curated offline dataset ground truth prevents any discordant submission from passing.
        save_crowd_consensus_polygons(
            &mut store,
            900,
            &[square_polygon(0.5, 0.5, 0.12)],
        );
        assert!(!store.tasks.contains_key(&target_idx));
        let discordant = polygons_to_pyrep(&[square_polygon(0.05, 0.05, 0.04)]);
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 603, target_idx, &discordant),
            (0.0, false)
        );
    });
}

#[test]
fn pve_105_vote_buckets_dedup_per_character_and_cap_submissions_in_place() {
    let repo = WorldRepository::with_demo_seed();
    repo.with_mut_snapshot(|snap| {
        let mut store = ProjectDiscoveryStore::default();
        let std_idx = 31;
        let good = polygons_to_pyrep(&dataset_reference_polygons(std_idx));
        let bad = polygons_to_pyrep(&[square_polygon(0.05, 0.05, 0.04)]);

        // Same character submitting repeatedly must deduplicate in place and cannot self-confirm consensus.
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 701, std_idx, &good),
            (1.0, true)
        );
        let (acc_dup, ok_dup) =
            grade_and_record_classification(snap, &mut store, 701, std_idx, &good);
        assert!(ok_dup && (acc_dup - 1.0).abs() < 1e-9);
        assert_eq!(
            snap.seasons_and_campaigns.project_discovery_votes[&std_idx]
                .submissions
                .len(),
            1,
            "per-character dedup must prevent duplicate entries for char 701"
        );
        assert!(
            !store.task_consensus_by_index.contains_key(&std_idx),
            "single character must not lock task_consensus_by_index alone"
        );

        // Distinct second accurate character locks consensus.
        let (_, ok_p2) = grade_and_record_classification(snap, &mut store, 702, std_idx, &good);
        assert!(ok_p2);
        assert_eq!(store.task_consensus_by_index.get(&std_idx), Some(&true));

        // Spamming 90 inaccurate alt characters keeps bucket bounded at MAX_VOTE_SUBMISSIONS_PER_TASK
        // without evicting the established accurate votes.
        for alt in 800..890 {
            assert_eq!(
                grade_and_record_classification(snap, &mut store, alt, std_idx, &bad),
                (0.0, false)
            );
        }
        let bucket = &snap.seasons_and_campaigns.project_discovery_votes[&std_idx];
        assert_eq!(bucket.submissions.len(), MAX_VOTE_SUBMISSIONS_PER_TASK);
        assert!(
            bucket.submissions.iter().any(|s| s.0 == 701 && s.2)
                && bucket.submissions.iter().any(|s| s.0 == 702 && s.2),
            "inaccurate vote spam must not evict accurate votes"
        );
    });
}

#[test]
fn pve_106_107_161_163_control_rule_v24_schema_normalized_coords_and_prepared_iou() {
    // PVE-106: single control-task predicate matches build_sample_task across all indices
    for idx in 1..=25 {
        let task = build_sample_task(idx, ACTIVE_PROJECT_ID, 10);
        let expected_type = if is_control_task(idx) {
            "control"
        } else {
            "standard"
        };
        assert_eq!(task.task_type.as_deref(), Some(expected_type));
    }

    // PVE-107 & PVE-163: V24 JSON/Dict/KeyVal schema accepted; legacy guessed keys & pixel/mixed scales rejected
    let v24_json = PyRep::String(
        r#"{"skip":false,"polygons":[{"vertices":[[0.2,0.2],[0.4,0.2],[0.4,0.4],[0.2,0.4]]}]}"#
            .into(),
    );
    let parsed_v24 = extract_submission_polygons(&v24_json).expect("valid V24 payload");
    assert_eq!(parsed_v24.len(), 1);
    assert_eq!(parsed_v24[0].len(), 4);

    let per_poly_points_key = PyRep::String(
        r#"{"polygons":[{"points":[[0.2,0.2],[0.4,0.2],[0.4,0.4]]}]}"#.into(),
    );
    assert!(extract_submission_polygons(&per_poly_points_key).is_none());

    for bad_key in ["gates", "classification", "points", "vertices", "shapes", "selections"] {
        let bad_json = PyRep::String(format!(
            r#"{{"{bad_key}":[[[0.2,0.2],[0.4,0.2],[0.4,0.4]]]}}"#
        ));
        assert!(
            extract_submission_polygons(&bad_json).is_none(),
            "guessed key {bad_key} must be rejected"
        );
    }

    // Mixed normalized + out-of-bounds (>1.5) coordinates must be rejected, never divided by 512
    let mixed_scale = PyRep::String(
        r#"{"polygons":[[[0.1,0.1],[0.5,0.1],[2.0,0.5]]]}"#.into(),
    );
    assert!(extract_submission_polygons(&mixed_scale).is_none());
    let pixel_space = PyRep::String(
        r#"{"polygons":[[[100.0,100.0],[200.0,100.0],[200.0,200.0],[100.0,200.0]]]}"#.into(),
    );
    assert!(extract_submission_polygons(&pixel_space).is_none());

    // PVE-161: PreparedSubmission grading matches direct compute_polygons_iou on control, concave, and grid fallback
    let ctrl_idx = 15;
    let ctrl_ref = control_solution_polygons(ctrl_idx);
    let [tx, ty] = sample_target_center_norm(ctrl_idx);
    let concave = vec![vec![
        [tx - 0.12, ty - 0.12],
        [tx + 0.12, ty - 0.12],
        [tx + 0.12, ty],
        [tx, ty],
        [tx, ty + 0.12],
        [tx - 0.12, ty + 0.12],
    ]];
    let prep_concave = prepare_submission(concave.clone());
    assert!(!prep_concave.any_self_intersection);
    assert!(prep_concave.disjoint_triangulation.is_some());
    let (acc_c, ok_c) =
        evaluate_prepared_against_reference(&prep_concave, ctrl_idx, &GradingReference::Control);
    assert!(ok_c);
    assert!((acc_c - compute_polygons_iou(&concave, &ctrl_ref)).abs() < 1e-12);

    // Overlapping duplicate polygons trigger grid fallback cleanly via PreparedSubmission
    let std_ref = dataset_reference_polygons(14);
    let overlap_polys = vec![std_ref[0].clone(), std_ref[0].clone()];
    let prep_overlap = prepare_submission(overlap_polys.clone());
    assert!(prep_overlap.disjoint_triangulation.is_none());
    let (acc_o, ok_o) = evaluate_prepared_against_reference(
        &prep_overlap,
        14,
        &GradingReference::StandardWithGroundTruth(Some(std_ref.clone())),
    );
    assert!(ok_o);
    assert!((acc_o - compute_polygons_iou(&overlap_polys, &std_ref)).abs() < 1e-12);
    assert!(acc_o >= 0.95);
    let prep_single_std = prepare_submission(std_ref.clone());
    let (acc_s, ok_s) = evaluate_prepared_against_reference(
        &prep_single_std,
        14,
        &GradingReference::StandardWithGroundTruth(Some(std_ref.clone())),
    );
    assert!(ok_s && (acc_s - 1.0).abs() < 1e-12);
}

#[test]
fn pve_102_account_dedup_and_pairwise_iou_consensus_lock() {
    let repo = WorldRepository::with_demo_seed();
    repo.with_mut_snapshot(|snap| {
        let mut store = ProjectDiscoveryStore::default();

        // 1. PD-01: Two distinct characters belonging to the SAME account (user_id = 777)
        // must count as only 1 account vote and MUST NOT lock crowd consensus on standard task 1.
        let template = snap.characters.values().next().unwrap().clone();
        for (cid, name) in [(91_000_001_i64, "AltOne"), (91_000_002_i64, "AltTwo")] {
            let mut ch = template.clone();
            ch.character_id = cid;
            ch.user_id = 777;
            ch.name = name.into();
            snap.characters.insert(cid, ch);
        }
        let mut acc2_ch = template;
        acc2_ch.character_id = 91_000_003;
        acc2_ch.user_id = 778;
        acc2_ch.name = "SecondAccount".into();
        snap.characters.insert(91_000_003, acc2_ch);

        let gt1 = dataset_reference_polygons(1);
        let gt1_rep = polygons_to_pyrep(&gt1);
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 91_000_001, 1, &gt1_rep),
            (1.0, true)
        );
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 91_000_002, 1, &gt1_rep),
            (1.0, true)
        );
        assert!(
            !store.task_consensus_by_index.contains_key(&1),
            "2 characters on same user_id must not lock consensus"
        );
        assert!(load_crowd_consensus_polygons(&store, 1).is_none());
        assert_eq!(
            snapshot_grading_reference_parts(
                &store,
                &snap.seasons_and_campaigns.project_discovery_votes,
                &snap.characters,
                1,
            ),
            GradingReference::StandardWithGroundTruth(None)
        );
        // Second distinct account locks consensus cleanly.
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 91_000_003, 1, &gt1_rep),
            (1.0, true)
        );
        assert_eq!(store.task_consensus_by_index.get(&1), Some(&true));
        assert_eq!(load_crowd_consensus_polygons(&store, 1), Some(gt1.clone()));

        // 2. PD-02: Disagreeing borderline polygons from 2 distinct accounts (both passing gt IoU >= 0.50,
        // but pairwise IoU < 0.35) MUST NOT lock crowd consensus.
        let left_half = vec![vec![
            [0.53, 0.27],
            [0.65, 0.24],
            [0.65, 0.47],
            [0.61, 0.48],
            [0.53, 0.39],
        ]];
        let right_half = vec![vec![
            [0.63, 0.245],
            [0.65, 0.24],
            [0.75, 0.31],
            [0.74, 0.45],
            [0.63, 0.475],
        ]];
        assert!(compute_polygons_iou(&left_half, &gt1) >= STANDARD_IOU_ACCURACY_THRESHOLD);
        assert!(compute_polygons_iou(&right_half, &gt1) >= STANDARD_IOU_ACCURACY_THRESHOLD);
        assert!(
            compute_polygons_iou(&left_half, &right_half) < CONTROL_IOU_ACCURACY_THRESHOLD,
            "left_half and right_half must strongly disagree pairwise"
        );

        let std_disagree = 26; // wraps to Panel 1 (standard)
        let (acc_l, ok_l) = grade_and_record_classification(
            snap,
            &mut store,
            80_001,
            std_disagree,
            &polygons_to_pyrep(&left_half),
        );
        assert!(ok_l && acc_l >= STANDARD_IOU_ACCURACY_THRESHOLD);
        let (acc_r, ok_r) = grade_and_record_classification(
            snap,
            &mut store,
            80_002,
            std_disagree,
            &polygons_to_pyrep(&right_half),
        );
        assert!(ok_r && acc_r >= STANDARD_IOU_ACCURACY_THRESHOLD);
        assert!(
            !store.task_consensus_by_index.contains_key(&std_disagree),
            "disagreeing borderline polygons must not lock consensus"
        );
        assert!(load_crowd_consensus_polygons(&store, std_disagree).is_none());

        // Third account submitting exact GT agrees pairwise with left_half and right_half -> locks exact GT.
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 80_003, std_disagree, &gt1_rep),
            (1.0, true)
        );
        assert_eq!(store.task_consensus_by_index.get(&std_disagree), Some(&true));
        assert_eq!(load_crowd_consensus_polygons(&store, std_disagree), Some(gt1.clone()));

        // 2b. Same-account candidate hedging regression: Account 777's char_a submits left_half (higher iou_gt),
        // Account 778 submits right_half (lower iou_gt), and Account 777's char_b submits right_half ->
        // MUST NOT lock right_half because char_b cannot hedge a second shape for Account 777.
        let std_hedge = 101; // wraps to Panel 1 (standard)
        assert!(compute_polygons_iou(&left_half, &gt1) > compute_polygons_iou(&right_half, &gt1));
        assert!(
            grade_and_record_classification(
                snap,
                &mut store,
                91_000_001,
                std_hedge,
                &polygons_to_pyrep(&left_half),
            )
            .1
        );
        assert!(
            grade_and_record_classification(
                snap,
                &mut store,
                91_000_003,
                std_hedge,
                &polygons_to_pyrep(&right_half),
            )
            .1
        );
        assert!(
            grade_and_record_classification(
                snap,
                &mut store,
                91_000_002,
                std_hedge,
                &polygons_to_pyrep(&right_half),
            )
            .1
        );
        assert!(
            !store.task_consensus_by_index.contains_key(&std_hedge),
            "same-account sibling char must not hedge a second polygon against peer"
        );
        assert!(load_crowd_consensus_polygons(&store, std_hedge).is_none());

        // 2c. Legacy pre-upgrade TaskVoteBucket without submission_voters: single pre-existing
        // crowd_consensus_polygons + 1 legacy char vote must NOT mark task_consensus_by_index = true
        // when a sibling char on the SAME account submits.
        let std_legacy = 126; // wraps to Panel 1 (standard)
        save_crowd_consensus_polygons(&mut store, std_legacy, &left_half);
        snap.seasons_and_campaigns.project_discovery_votes.insert(
            std_legacy,
            TaskVoteBucket {
                submissions: vec![(91_000_001, [0.6, 0.36], true)],
                consensus_centroid: Some([0.6, 0.36]),
                ..Default::default()
            },
        );
        assert!(
            grade_and_record_classification(snap, &mut store, 91_000_002, std_legacy, &gt1_rep).1
        );
        assert!(
            !store.task_consensus_by_index.contains_key(&std_legacy),
            "legacy single-account bucket must not promote pre-upgrade crowd consensus alone"
        );
        // Second distinct account (91_000_003) promotes consensus properly AND upgrades inferior left_half to gt1.
        assert!(
            grade_and_record_classification(snap, &mut store, 91_000_003, std_legacy, &gt1_rep).1
        );
        assert_eq!(store.task_consensus_by_index.get(&std_legacy), Some(&true));
        assert_eq!(load_crowd_consensus_polygons(&store, std_legacy), Some(gt1.clone()));

        // 2d. PD-R3-01: Valid legacy left_half + disagreeing Account 2 (right_half, pairwise IoU < 0.50)
        // MUST NOT promote left_half; instead unconfirmed left_half is migrated into pending_candidates
        // alongside right_half until Account 3 (gt1) agrees and locks the higher-iou_gt gt1.
        let std_legacy_disagree = 151; // wraps to Panel 1 (standard)
        save_crowd_consensus_polygons(&mut store, std_legacy_disagree, &left_half);
        snap.seasons_and_campaigns.project_discovery_votes.insert(
            std_legacy_disagree,
            TaskVoteBucket {
                submissions: vec![(91_000_001, [0.6, 0.36], true)],
                consensus_centroid: Some([0.6, 0.36]),
                ..Default::default()
            },
        );
        assert!(
            grade_and_record_classification(
                snap,
                &mut store,
                91_000_003,
                std_legacy_disagree,
                &polygons_to_pyrep(&right_half),
            )
            .1
        );
        assert!(
            !store.task_consensus_by_index.contains_key(&std_legacy_disagree),
            "disagreeing second account must not promote pre-upgrade left_half"
        );
        assert!(
            load_crowd_consensus_polygons(&store, std_legacy_disagree).is_none(),
            "unconfirmed legacy left_half must be stripped from store.tasks into pending_candidates"
        );
        assert_eq!(
            snap.seasons_and_campaigns
                .project_discovery_votes
                .get(&std_legacy_disagree)
                .map(|b| b.pending_candidates.len()),
            Some(2)
        );
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 80_003, std_legacy_disagree, &gt1_rep),
            (1.0, true)
        );
        assert_eq!(store.task_consensus_by_index.get(&std_legacy_disagree), Some(&true));
        assert_eq!(
            load_crowd_consensus_polygons(&store, std_legacy_disagree),
            Some(gt1.clone())
        );

        // 2d-direct: Valid legacy left_half + agreeing gt1 directly from Account 2 upgrades to gt1.
        let std_legacy_upgrade = 176; // wraps to Panel 1 (standard)
        save_crowd_consensus_polygons(&mut store, std_legacy_upgrade, &left_half);
        snap.seasons_and_campaigns.project_discovery_votes.insert(
            std_legacy_upgrade,
            TaskVoteBucket {
                submissions: vec![(91_000_001, [0.6, 0.36], true)],
                consensus_centroid: Some([0.6, 0.36]),
                ..Default::default()
            },
        );
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 91_000_003, std_legacy_upgrade, &gt1_rep),
            (1.0, true)
        );
        assert_eq!(store.task_consensus_by_index.get(&std_legacy_upgrade), Some(&true));
        assert_eq!(
            load_crowd_consensus_polygons(&store, std_legacy_upgrade),
            Some(gt1.clone())
        );

        // 2e. PD-R3-01: Disjoint/invalid legacy crowd_consensus_polygons or corrupt JSON key must be
        // stripped and routed through normal pending_candidates quorum instead of locking out exact GT.
        let std_legacy_bad = 201; // wraps to Panel 1 (standard)
        let disjoint_legacy = vec![square_polygon(0.08, 0.08, 0.04)];
        save_crowd_consensus_polygons(&mut store, std_legacy_bad, &disjoint_legacy);
        snap.seasons_and_campaigns.project_discovery_votes.insert(
            std_legacy_bad,
            TaskVoteBucket {
                submissions: vec![(91_000_001, [0.08, 0.08], true)],
                consensus_centroid: Some([0.08, 0.08]),
                ..Default::default()
            },
        );
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 91_000_003, std_legacy_bad, &gt1_rep),
            (1.0, true)
        );
        assert!(
            !store.task_consensus_by_index.contains_key(&std_legacy_bad),
            "invalid disjoint legacy crowd polygon must not be locked on second account"
        );
        assert!(load_crowd_consensus_polygons(&store, std_legacy_bad).is_none());
        // A second valid agreeing account locks exact gt1 cleanly.
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 80_003, std_legacy_bad, &gt1_rep),
            (1.0, true)
        );
        assert_eq!(store.task_consensus_by_index.get(&std_legacy_bad), Some(&true));
        assert_eq!(load_crowd_consensus_polygons(&store, std_legacy_bad), Some(gt1.clone()));

        // Corrupt non-polygon JSON under CROWD_CONSENSUS_POLYGONS_KEY must report task_has_crowd_consensus == false
        // and be cleanly replaced through normal quorum.
        let std_legacy_corrupt = 226; // wraps to Panel 1 (standard)
        let mut corrupt_task = build_sample_task(std_legacy_corrupt, ACTIVE_PROJECT_ID, 10);
        let mut val: serde_json::Value =
            serde_json::from_str(corrupt_task.payload_json.as_deref().unwrap()).unwrap();
        val["crowd_consensus_polygons"] = serde_json::json!("corrupt_legacy_payload");
        corrupt_task.payload_json = Some(val.to_string());
        assert!(!task_has_crowd_consensus(&corrupt_task));
        store.tasks.insert(std_legacy_corrupt, corrupt_task);
        assert!(load_crowd_consensus_polygons(&store, std_legacy_corrupt).is_none());
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 91_000_001, std_legacy_corrupt, &gt1_rep),
            (1.0, true)
        );
        assert!(!store.task_consensus_by_index.contains_key(&std_legacy_corrupt));
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 91_000_003, std_legacy_corrupt, &gt1_rep),
            (1.0, true)
        );
        assert_eq!(store.task_consensus_by_index.get(&std_legacy_corrupt), Some(&true));
        assert_eq!(load_crowd_consensus_polygons(&store, std_legacy_corrupt), Some(gt1.clone()));

        // 2f. PD-R4-02: Pre-upgrade CONFIRMED task (task_consensus_by_index == Some(true), >= 2 old
        // accounts, crowd_consensus_polygons lacking OFFLINE_DATASET_SOURCE) on task_idx = 6 where the
        // pre-upgrade panel center [0.29, 0.41] is disjoint from curated OFFLINE_FLOW_CYTOMETRY_DATASET[5]
        // [0.62..0.86, 0.60..0.84] must NOT lock out exact curated GT; it must drop stale consensus and
        // re-establish consensus through pending_candidates with OFFLINE_DATASET_SOURCE stamped.
        let upgraded_task_6 = 6_i64;
        let pre_upgrade_disjoint_6 = vec![square_polygon(0.29, 0.41, 0.10)];
        let legacy_payload_6 = serde_json::json!({
            "task_id": "task_6",
            "task_number": 6,
            "project_id": ACTIVE_PROJECT_ID,
            "crowd_consensus_polygons": pre_upgrade_disjoint_6,
        })
        .to_string();
        store.tasks.insert(
            upgraded_task_6,
            crate::services::project_discovery::ProjectDiscoveryTaskData {
                task_id: "task_6".into(),
                task_number: 6,
                project_id: ACTIVE_PROJECT_ID.into(),
                url: "https://projectdiscovery.eveonline.com/tasks/task_6".into(),
                samples: 10,
                fetch_count: 1,
                task_type: Some("standard".into()),
                payload_json: Some(legacy_payload_6),
            },
        );
        store.task_consensus_by_index.insert(upgraded_task_6, true);
        snap.seasons_and_campaigns.project_discovery_votes.insert(
            upgraded_task_6,
            TaskVoteBucket {
                submissions: vec![
                    (91_000_001, [0.29, 0.41], true),
                    (91_000_003, [0.29, 0.41], true),
                ],
                consensus_centroid: Some([0.29, 0.41]),
                ..Default::default()
            },
        );
        assert_eq!(
            snapshot_grading_reference_parts(
                &store,
                &snap.seasons_and_campaigns.project_discovery_votes,
                &snap.characters,
                upgraded_task_6,
            ),
            GradingReference::StandardWithGroundTruth(None),
            "pre-upgrade confirmed task lacking OFFLINE_DATASET_SOURCE must not be trusted"
        );
        let gt6 = dataset_reference_polygons(upgraded_task_6);
        let gt6_rep = polygons_to_pyrep(&gt6);
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 80_001, upgraded_task_6, &gt6_rep),
            (1.0, true)
        );
        assert!(
            !store.task_consensus_by_index.contains_key(&upgraded_task_6),
            "stale pre-upgrade task_consensus_by_index must be cleared when dropping disjoint legacy consensus"
        );
        let after_drop_json: serde_json::Value = serde_json::from_str(
            store
                .tasks
                .get(&upgraded_task_6)
                .and_then(|t| t.payload_json.as_deref())
                .unwrap(),
        )
        .unwrap();
        assert!(
            after_drop_json.get("crowd_consensus_polygons").is_none(),
            "disjoint pre-upgrade crowd_consensus_polygons must be removed from store.tasks"
        );
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 80_002, upgraded_task_6, &gt6_rep),
            (1.0, true)
        );
        assert_eq!(store.task_consensus_by_index.get(&upgraded_task_6), Some(&true));
        assert_eq!(load_crowd_consensus_polygons(&store, upgraded_task_6), Some(gt6.clone()));
        let locked_json: serde_json::Value = serde_json::from_str(
            store
                .tasks
                .get(&upgraded_task_6)
                .and_then(|t| t.payload_json.as_deref())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            locked_json.get("dataset_source").and_then(|v| v.as_str()),
            Some(crate::services::project_discovery::dataset::OFFLINE_DATASET_SOURCE)
        );
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 80_003, upgraded_task_6, &gt6_rep),
            (1.0, true)
        );

        // Pre-upgrade confirmed task lacking dataset_source whose polygons STILL overlap curated GT
        // (IoU >= 0.50) upgrades cleanly to the higher-iou_gt submission and stamps OFFLINE_DATASET_SOURCE.
        let upgraded_task_7 = 7_i64;
        let [c7x, c7y] = sample_target_center_norm(upgraded_task_7);
        let legacy_overlap_7 = vec![square_polygon(c7x, c7y, 0.10)];
        let gt7 = dataset_reference_polygons(upgraded_task_7);
        assert!(compute_polygons_iou(&legacy_overlap_7, &gt7) >= STANDARD_IOU_ACCURACY_THRESHOLD);
        let legacy_payload_7 = serde_json::json!({
            "task_id": "task_7",
            "task_number": 7,
            "project_id": ACTIVE_PROJECT_ID,
            "crowd_consensus_polygons": legacy_overlap_7,
        })
        .to_string();
        store.tasks.insert(
            upgraded_task_7,
            crate::services::project_discovery::ProjectDiscoveryTaskData {
                task_id: "task_7".into(),
                task_number: 7,
                project_id: ACTIVE_PROJECT_ID.into(),
                url: "https://projectdiscovery.eveonline.com/tasks/task_7".into(),
                samples: 10,
                fetch_count: 1,
                task_type: Some("standard".into()),
                payload_json: Some(legacy_payload_7),
            },
        );
        store.task_consensus_by_index.insert(upgraded_task_7, true);
        snap.seasons_and_campaigns.project_discovery_votes.insert(
            upgraded_task_7,
            TaskVoteBucket {
                submissions: vec![
                    (91_000_001, [c7x, c7y], true),
                    (91_000_003, [c7x, c7y], true),
                ],
                consensus_centroid: Some([c7x, c7y]),
                ..Default::default()
            },
        );
        assert_eq!(
            grade_and_record_classification(
                snap,
                &mut store,
                80_001,
                upgraded_task_7,
                &polygons_to_pyrep(&gt7),
            ),
            (1.0, true)
        );
        assert_eq!(store.task_consensus_by_index.get(&upgraded_task_7), Some(&true));
        assert_eq!(load_crowd_consensus_polygons(&store, upgraded_task_7), Some(gt7));

        // 3. PD-02 arrival order independence: lower-IoU Pilot 1 followed by exact-GT Pilot 2 locks exact GT,
        // AND exact-GT Pilot 1 followed by lower-IoU Pilot 2 also locks exact GT, so Pilot 3 gets 1.0!
        let [c1x, c1y] = sample_target_center_norm(1);
        let approx_box = vec![square_polygon(c1x, c1y, 0.10)];
        assert!(compute_polygons_iou(&approx_box, &gt1) >= STANDARD_IOU_ACCURACY_THRESHOLD);
        assert!(compute_polygons_iou(&approx_box, &gt1) < 0.90);

        let std_exact_first = 51; // wraps to Panel 1
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 81_001, std_exact_first, &gt1_rep),
            (1.0, true)
        );
        let (_, ok_box2) = grade_and_record_classification(
            snap,
            &mut store,
            81_002,
            std_exact_first,
            &polygons_to_pyrep(&approx_box),
        );
        assert!(ok_box2);
        assert_eq!(
            load_crowd_consensus_polygons(&store, std_exact_first),
            Some(gt1.clone()),
            "exact GT Pilot 1 must beat lower-IoU Pilot 2"
        );
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 81_003, std_exact_first, &gt1_rep),
            (1.0, true)
        );

        let std_box_first = 76; // wraps to Panel 1
        let (_, ok_box1) = grade_and_record_classification(
            snap,
            &mut store,
            82_001,
            std_box_first,
            &polygons_to_pyrep(&approx_box),
        );
        assert!(ok_box1);
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 82_002, std_box_first, &gt1_rep),
            (1.0, true)
        );
        assert_eq!(
            load_crowd_consensus_polygons(&store, std_box_first),
            Some(gt1.clone()),
            "exact GT Pilot 2 must beat lower-IoU Pilot 1"
        );

        // 4. PD-R2-01 / PD-R3-03: build_training_task_response must decode to the wrapped
        // V24_TRAINING_SAMPLES[(k - 1) % 5] geometry and never match any live panel ground truth.
        let live_panels: Vec<Vec<Vec<[f64; 2]>>> = (1..=25).map(dataset_reference_polygons).collect();
        for k in 1..=105 {
            let rep = build_training_task_response(k, 1);
            let sol = rep.dict_get("solution").expect("training solution");
            let decoded = extract_submission_polygons(sol)
                .expect("training solution must decode to valid normalized gate polygons");
            let expected_wrapped: Vec<Vec<[f64; 2]>> = crate::services::project_discovery::dataset::V24_TRAINING_SAMPLES
                [((k - 1) as usize) % crate::services::project_discovery::dataset::V24_TRAINING_SAMPLES.len()]
            .ground_truth_polygons
            .iter()
            .map(|p| p.to_vec())
            .collect();
            assert_eq!(
                decoded, expected_wrapped,
                "build_training_task_response({k}) must match wrapped V24_TRAINING_SAMPLES slot"
            );
            for (idx0, live_polys) in live_panels.iter().enumerate() {
                assert_ne!(
                    &decoded,
                    live_polys,
                    "build_training_task_response({k}) must not expose panel {} ground truth",
                    idx0 + 1
                );
            }
        }

        // 5. PD-R3-02: Unconfirmed pending_candidates across distinct task keys must be bounded at
        // MAX_PENDING_CANDIDATE_TASKS by evicting lowest unconfirmed task indices.
        let mut spam_indices = Vec::new();
        let mut cand_idx = 2_001_i64;
        while spam_indices.len() < MAX_PENDING_CANDIDATE_TASKS + 20 {
            if !is_control_task(cand_idx) {
                spam_indices.push(cand_idx);
            }
            cand_idx += 1;
        }
        for &idx in &spam_indices {
            let gt_rep = polygons_to_pyrep(&dataset_reference_polygons(idx));
            assert_eq!(
                grade_and_record_classification(snap, &mut store, 91_000_001, idx, &gt_rep),
                (1.0, true)
            );
        }
        let non_empty_buckets = snap
            .seasons_and_campaigns
            .project_discovery_votes
            .values()
            .filter(|b| !b.pending_candidates.is_empty())
            .count();
        assert!(
            non_empty_buckets <= MAX_PENDING_CANDIDATE_TASKS,
            "unconfirmed pending_candidates buckets ({non_empty_buckets}) exceeded cap {MAX_PENDING_CANDIDATE_TASKS}"
        );
        let evicted_idx = spam_indices[0];
        let retained_idx = *spam_indices.last().unwrap();
        assert!(
            snap.seasons_and_campaigns
                .project_discovery_votes
                .get(&evicted_idx)
                .is_some_and(|b| b.pending_candidates.is_empty()),
            "lowest unconfirmed task index {evicted_idx} must have pending_candidates cleared"
        );
        assert!(
            snap.seasons_and_campaigns
                .project_discovery_votes
                .get(&retained_idx)
                .is_some_and(|b| !b.pending_candidates.is_empty()),
            "most recent unconfirmed task index {retained_idx} must retain pending_candidates"
        );
        // Evicted bucket cannot falsely lock consensus from a single second-account submission;
        // two fresh agreeing accounts still establish consensus properly.
        let evicted_gt = dataset_reference_polygons(evicted_idx);
        let evicted_rep = polygons_to_pyrep(&evicted_gt);
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 91_000_003, evicted_idx, &evicted_rep),
            (1.0, true)
        );
        assert!(
            !store.task_consensus_by_index.contains_key(&evicted_idx),
            "evicted bucket must not lock with only 1 fresh pending candidate"
        );
        assert_eq!(
            grade_and_record_classification(snap, &mut store, 80_003, evicted_idx, &evicted_rep),
            (1.0, true)
        );
        assert_eq!(store.task_consensus_by_index.get(&evicted_idx), Some(&true));
        assert_eq!(load_crowd_consensus_polygons(&store, evicted_idx), Some(evicted_gt));
    });
}

#[test]
fn curated_standard_panels_reject_first_submitter_farming_polygons_and_reward_accurate_gates() {
    use std::collections::HashSet;

    let repo = WorldRepository::with_demo_seed();
    repo.with_mut_snapshot(|snap| {
        let mut store = ProjectDiscoveryStore::default();
        let mut seen_uuids = HashSet::new();

        for idx in 1..=25 {
            let task = build_sample_task(idx, ACTIVE_PROJECT_ID, 0);
            let payload: serde_json::Value =
                serde_json::from_str(task.payload_json.as_deref().expect("payload_json"))
                    .expect("valid payload JSON");
            assert_eq!(
                payload.get("dataset_source").and_then(|v| v.as_str()),
                Some("evomu_offline_curated_flow_cytometry_v1")
            );
            assert_eq!(
                payload.get("offline_mock_dataset").and_then(|v| v.as_bool()),
                Some(true)
            );
            let uuid = payload["task_uuid"].as_str().expect("task_uuid").to_string();
            assert!(
                seen_uuids.insert(uuid),
                "curated sample UUIDs must stay distinct across indices 1..=25 (dup at idx={idx})"
            );

            if is_control_task(idx) {
                continue;
            }

            let [tx, ty] = sample_target_center_norm(idx);
            let opp_x = if tx < 0.5 { 0.85 } else { 0.15 };
            let opp_y = if ty < 0.5 { 0.85 } else { 0.15 };
            let farming_candidates = [
                ("full_canvas", square_polygon(0.5, 0.5, 0.5)),
                ("oversized_box", square_polygon(0.5, 0.5, 0.40)),
                ("tiny_square", square_polygon(tx, ty, 0.01)),
                ("opposite_quadrant", square_polygon(opp_x, opp_y, 0.08)),
                (
                    "self_intersecting_bowtie",
                    vec![
                        [tx - 0.10, ty - 0.10],
                        [tx + 0.10, ty + 0.10],
                        [tx + 0.10, ty - 0.10],
                        [tx - 0.10, ty + 0.10],
                    ],
                ),
            ];
            for (label, poly) in farming_candidates {
                let rep = polygons_to_pyrep(&[poly]);
                let (acc, ok) = grade_and_record_classification(snap, &mut store, 910, idx, &rep);
                assert!(
                    !ok && acc < STANDARD_IOU_ACCURACY_THRESHOLD,
                    "standard curated panel idx={idx} must reject first-submitter farm `{label}` (got acc={acc}, ok={ok})"
                );
            }

            let gt_rep = polygons_to_pyrep(&dataset_reference_polygons(idx));
            let (acc_gt, ok_gt) =
                grade_and_record_classification(snap, &mut store, 911, idx, &gt_rep);
            assert!(
                ok_gt && (acc_gt - 1.0).abs() < 1e-9,
                "standard curated panel idx={idx} must accept curated ground truth (got acc={acc_gt}, ok={ok_gt})"
            );
        }
        assert_eq!(seen_uuids.len(), 25);
    });
}
