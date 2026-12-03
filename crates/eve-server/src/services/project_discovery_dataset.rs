//! Offline curated flow cytometry sample dataset for Project Discovery (`mcgill-polyseg`).
//!
//! # Offline Provenance
//! Live Tranquility Project Discovery tasks, flow cytometry scatter images, and historical
//! community consensus polygons are hosted on CCP/MMOS external servers and are absent from
//! V24 client files and `.fsdbinary` archives. This module provides an explicit, deterministic
//! **offline curated dataset** (`OFFLINE_DATASET_SOURCE`) of 25 immunophenotyping panels plus
//! the 5 V24 client tutorial samples so local servers can issue reproducible cytometry panels,
//! local `evomu-offline://` asset URIs, and strict multi-vertex ground-truth gate polygons for
//! 2D IoU grading without contacting external hosts or rubber-stamping arbitrary shapes.
#![forbid(unsafe_code)]

use crate::services::project_discovery::ACTIVE_PROJECT_ID;

/// Explicit provenance marker embedded in every offline task payload.
pub const OFFLINE_DATASET_SOURCE: &str = "evomu_offline_curated_flow_cytometry_v1";

/// Offline URI scheme prefix used for local asset and training descriptors.
/// Includes the trailing slash to prevent prefix-matching spoofed authorities.
pub const OFFLINE_URI_PREFIX: &str = "evomu-offline://projectdiscovery/";

/// V24 client pixel extent used when projecting normalized `[0.0..=1.0]` cluster metadata.
pub const SAMPLE_IMAGE_PIXEL_EXTENT: f64 = 512.0;

/// Single cell-population cluster metadata included in task payloads (never reveals exact gate vertices).
#[derive(Debug, Clone, Copy)]
pub struct CytometryClusterSpec {
    pub id: u8,
    pub name: &'static str,
    pub center_norm: [f64; 2],
    pub radius_px: f64,
    pub events: u32,
}

/// Curated offline flow cytometry sample panel with multi-vertex ground-truth gate polygon(s).
#[derive(Debug, Clone, Copy)]
pub struct OfflineCytometrySample {
    pub sample_uuid: &'static str,
    pub panel_code: &'static str,
    pub cell_type: &'static str,
    pub channels: [&'static str; 2],
    pub fluorophores: [&'static str; 4],
    pub markers: [&'static str; 4],
    pub clusters: &'static [CytometryClusterSpec],
    pub ground_truth_polygons: &'static [&'static [[f64; 2]]],
}

/// Curated V24 tutorial sample matching `projectdiscovery/client/projects/covid/gameplaymodes/tutorial/`.
#[derive(Debug, Clone, Copy)]
pub struct OfflineTrainingSample {
    pub sample_uuid: &'static str,
    pub ground_truth_polygons: &'static [&'static [[f64; 2]]],
}

/// Authentic V24 tutorial sample UUIDs paired with distinct curated multi-vertex cytometry gates.
pub const V24_TRAINING_SAMPLES: [OfflineTrainingSample; 5] = [
    OfflineTrainingSample {
        sample_uuid: "ed134308-e080-49bc-be56-169a5f839c96",
        ground_truth_polygons: &[&[
            [0.24, 0.28],
            [0.36, 0.25],
            [0.44, 0.34],
            [0.41, 0.45],
            [0.28, 0.46],
            [0.22, 0.37],
        ]],
    },
    OfflineTrainingSample {
        sample_uuid: "be362d8b-4ff4-448b-877f-23b8c2cb4fe0",
        ground_truth_polygons: &[
            &[
                [0.18, 0.56],
                [0.29, 0.52],
                [0.35, 0.61],
                [0.31, 0.72],
                [0.19, 0.70],
            ],
            &[
                [0.58, 0.26],
                [0.72, 0.25],
                [0.76, 0.37],
                [0.65, 0.43],
                [0.56, 0.36],
            ],
        ],
    },
    OfflineTrainingSample {
        sample_uuid: "eb4c6403-e878-43cf-a009-9c8c566ae90f",
        ground_truth_polygons: &[&[
            [0.46, 0.48],
            [0.62, 0.46],
            [0.68, 0.57],
            [0.63, 0.69],
            [0.49, 0.70],
            [0.43, 0.59],
        ]],
    },
    OfflineTrainingSample {
        sample_uuid: "21cbef0c-684e-4a4c-b1fe-be6e24d894c2",
        ground_truth_polygons: &[&[
            [0.28, 0.18],
            [0.45, 0.18],
            [0.48, 0.30],
            [0.37, 0.35],
            [0.37, 0.44],
            [0.26, 0.42],
        ]],
    },
    OfflineTrainingSample {
        sample_uuid: "ff9f9a21-954b-4c1c-9a54-16b21cf17670",
        ground_truth_polygons: &[&[
            [0.60, 0.58],
            [0.75, 0.55],
            [0.83, 0.65],
            [0.78, 0.78],
            [0.64, 0.79],
            [0.57, 0.69],
        ]],
    },
];

// Curated 25-panel offline flow cytometry corpus spanning PBMC, T/B/NK, myeloid, and regulatory panels.
// Every panel defines biological markers, multi-population cluster centers, and non-trivial gate geometry.
pub const OFFLINE_FLOW_CYTOMETRY_DATASET: [OfflineCytometrySample; 25] = [
    // 1 (standard): PBMC T-Cell Lymphocyte gate centered near (0.64, 0.36)
    OfflineCytometrySample {
        sample_uuid: "a4c1e912-3f40-4b28-91d4-6e21a09c4101",
        panel_code: "PBMC-TCell-01",
        cell_type: "Peripheral Blood Mononuclear Cells (PBMC)",
        channels: ["FSC-A", "SSC-A"],
        fluorophores: ["FITC", "PE", "PerCP-Cy5.5", "APC"],
        markers: ["CD3", "CD4", "CD8", "CD45RA"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "Lymphocytes",
                center_norm: [0.64, 0.36],
                radius_px: 48.0,
                events: 4820,
            },
            CytometryClusterSpec {
                id: 2,
                name: "Monocytes",
                center_norm: [0.84, 0.62],
                radius_px: 42.0,
                events: 1740,
            },
            CytometryClusterSpec {
                id: 3,
                name: "Cellular Debris",
                center_norm: [0.16, 0.14],
                radius_px: 34.0,
                events: 1120,
            },
        ],
        ground_truth_polygons: &[&[
            [0.53, 0.27],
            [0.65, 0.24],
            [0.75, 0.31],
            [0.74, 0.45],
            [0.61, 0.48],
            [0.53, 0.39],
        ]],
    },
    // 2 (standard): B-Cell Isotype Maturation Panel
    OfflineCytometrySample {
        sample_uuid: "b7d2045c-8812-47a1-8e03-51c9b72d0202",
        panel_code: "BCELL-ISO-02",
        cell_type: "CD19+ B-Cell Maturation Panel",
        channels: ["CD19-APC", "CD20-BV421"],
        fluorophores: ["BV421", "FITC", "PE", "APC"],
        markers: ["CD19", "CD20", "IgD", "CD27"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "Memory B-Cells",
                center_norm: [0.30, 0.28],
                radius_px: 44.0,
                events: 3390,
            },
            CytometryClusterSpec {
                id: 2,
                name: "Naive B-Cells",
                center_norm: [0.72, 0.26],
                radius_px: 38.0,
                events: 2150,
            },
        ],
        ground_truth_polygons: &[&[
            [0.21, 0.20],
            [0.33, 0.18],
            [0.41, 0.26],
            [0.39, 0.37],
            [0.27, 0.38],
            [0.20, 0.30],
        ]],
    },
    // 3 (standard): NK / Innate Lymphoid Cell Subset
    OfflineCytometrySample {
        sample_uuid: "c3e9182a-510d-4c7e-a29f-7d44e18b0303",
        panel_code: "NK-ILC-03",
        cell_type: "Natural Killer & Innate Lymphoid Cells",
        channels: ["CD56-PE", "CD16-APC-Cy7"],
        fluorophores: ["FITC", "PE", "PE-Cy7", "APC-Cy7"],
        markers: ["CD3", "CD16", "CD56", "NKG2D"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "CD56dim CD16+ NK",
                center_norm: [0.61, 0.68],
                radius_px: 46.0,
                events: 5120,
            },
            CytometryClusterSpec {
                id: 2,
                name: "CD56bright NK",
                center_norm: [0.32, 0.78],
                radius_px: 32.0,
                events: 940,
            },
        ],
        ground_truth_polygons: &[&[
            [0.51, 0.59],
            [0.64, 0.57],
            [0.72, 0.65],
            [0.70, 0.78],
            [0.57, 0.79],
            [0.50, 0.70],
        ]],
    },
    // 4 (standard): Monocyte Classical / Non-Classical Panel
    OfflineCytometrySample {
        sample_uuid: "d91f440b-7c33-4e92-b510-2a88c04f0404",
        panel_code: "MONO-SUB-04",
        cell_type: "Monocyte Classical/Intermediate Lineage",
        channels: ["CD14-FITC", "CD16-PE"],
        fluorophores: ["FITC", "PE", "BV510", "APC"],
        markers: ["CD14", "CD16", "HLA-DR", "CCR2"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "Classical Monocytes",
                center_norm: [0.27, 0.69],
                radius_px: 50.0,
                events: 6280,
            },
            CytometryClusterSpec {
                id: 2,
                name: "Non-Classical Monocytes",
                center_norm: [0.68, 0.74],
                radius_px: 36.0,
                events: 1310,
            },
        ],
        ground_truth_polygons: &[&[
            [0.18, 0.59],
            [0.31, 0.58],
            [0.38, 0.66],
            [0.36, 0.79],
            [0.23, 0.80],
            [0.16, 0.70],
        ]],
    },
    // 5 (control): Regulatory T-Cell (Treg) Concave Gate (strictly disjoint from [0.01..0.09]^2)
    OfflineCytometrySample {
        sample_uuid: "e28a7b31-9045-41d6-93c8-4f12d66a0505",
        panel_code: "TREG-CTRL-05",
        cell_type: "Regulatory T-Cell (FOXP3+) Panel",
        channels: ["CD25-PE", "CD127-APC"],
        fluorophores: ["BV421", "PE", "PerCP", "APC"],
        markers: ["CD4", "CD25", "CD127", "FOXP3"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "CD25hi CD127lo Treg",
                center_norm: [0.35, 0.58],
                radius_px: 45.0,
                events: 2890,
            },
            CytometryClusterSpec {
                id: 2,
                name: "Conventional CD4+ T-Cells",
                center_norm: [0.74, 0.34],
                radius_px: 52.0,
                events: 5610,
            },
        ],
        ground_truth_polygons: &[&[
            [0.24, 0.49],
            [0.45, 0.49],
            [0.46, 0.58],
            [0.36, 0.59],
            [0.35, 0.69],
            [0.24, 0.68],
        ]],
    },
    // 6 (standard): Whole Blood Granulocyte Scatter
    OfflineCytometrySample {
        sample_uuid: "f50c2e64-1298-48b3-8c42-9b30e51d0606",
        panel_code: "GRAN-WB-06",
        cell_type: "Whole Blood Leukocytes (Lysed)",
        channels: ["CD45-V500", "SSC-A"],
        fluorophores: ["V500", "FITC", "PE", "APC"],
        markers: ["CD45", "CD15", "CD66b", "Siglec-8"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "Neutrophils",
                center_norm: [0.74, 0.72],
                radius_px: 54.0,
                events: 7920,
            },
            CytometryClusterSpec {
                id: 2,
                name: "Lymphocytes",
                center_norm: [0.29, 0.24],
                radius_px: 40.0,
                events: 3150,
            },
        ],
        ground_truth_polygons: &[&[
            [0.63, 0.62],
            [0.79, 0.60],
            [0.86, 0.70],
            [0.83, 0.83],
            [0.68, 0.84],
            [0.62, 0.74],
        ]],
    },
    // 7 (standard): Dendritic Cell Myeloid/Plasmacytoid Panel
    OfflineCytometrySample {
        sample_uuid: "18d4a907-6b21-4f54-a719-3e71b24c0707",
        panel_code: "DC-LINEAGE-07",
        cell_type: "Dendritic Cell Lineage-Negative Panel",
        channels: ["CD11c-APC", "CD123-PE"],
        fluorophores: ["FITC", "PE", "BV605", "APC"],
        markers: ["HLA-DR", "CD11c", "CD123", "CD141"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "Myeloid DC (cDC)",
                center_norm: [0.75, 0.29],
                radius_px: 42.0,
                events: 1640,
            },
            CytometryClusterSpec {
                id: 2,
                name: "Plasmacytoid DC (pDC)",
                center_norm: [0.24, 0.71],
                radius_px: 34.0,
                events: 980,
            },
        ],
        ground_truth_polygons: &[&[
            [0.66, 0.20],
            [0.80, 0.19],
            [0.86, 0.28],
            [0.82, 0.39],
            [0.69, 0.38],
            [0.64, 0.29],
        ]],
    },
    // 8 (standard): Cytotoxic CD8 Effector Memory
    OfflineCytometrySample {
        sample_uuid: "29a7c318-4e05-40a9-9f61-8c15d03e0808",
        panel_code: "CD8-EFF-08",
        cell_type: "Cytotoxic CD8+ Effector T-Cells",
        channels: ["CCR7-BV421", "CD45RA-FITC"],
        fluorophores: ["BV421", "FITC", "PE", "APC"],
        markers: ["CD8", "CCR7", "CD45RA", "GranzymeB"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "TEMRA CD8+",
                center_norm: [0.24, 0.45],
                radius_px: 44.0,
                events: 3880,
            },
            CytometryClusterSpec {
                id: 2,
                name: "Naive CD8+",
                center_norm: [0.76, 0.46],
                radius_px: 41.0,
                events: 2710,
            },
        ],
        ground_truth_polygons: &[&[
            [0.15, 0.36],
            [0.28, 0.34],
            [0.35, 0.43],
            [0.33, 0.55],
            [0.20, 0.56],
            [0.14, 0.47],
        ]],
    },
    // 9 (standard): Exhaustion Checkpoint Panel
    OfflineCytometrySample {
        sample_uuid: "3b61f52e-209a-4d37-84e5-1a92c47b0909",
        panel_code: "CHKPT-PD1-09",
        cell_type: "T-Cell Activation & Checkpoint Panel",
        channels: ["PD1-PE", "TIM3-APC"],
        fluorophores: ["FITC", "PE", "BV711", "APC"],
        markers: ["CD3", "PD-1", "TIM-3", "LAG-3"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "PD-1+ TIM-3- Activated",
                center_norm: [0.49, 0.25],
                radius_px: 43.0,
                events: 3420,
            },
            CytometryClusterSpec {
                id: 2,
                name: "Double-Positive Exhausted",
                center_norm: [0.78, 0.74],
                radius_px: 37.0,
                events: 1480,
            },
        ],
        ground_truth_polygons: &[&[
            [0.40, 0.16],
            [0.54, 0.15],
            [0.60, 0.24],
            [0.57, 0.35],
            [0.43, 0.35],
            [0.38, 0.25],
        ]],
    },
    // 10 (control): Acute-Phase PBMC Control Gate near (0.71, 0.55)
    OfflineCytometrySample {
        sample_uuid: "4c82d63f-a714-46c2-b802-6d53e90a1010",
        panel_code: "PBMC-CTRL-10",
        cell_type: "Peripheral Blood Mononuclear Cells (PBMC)",
        channels: ["FSC-A", "SSC-A"],
        fluorophores: ["FITC", "PE", "PerCP-Cy5.5", "APC"],
        markers: ["CD3", "CD4", "CD8", "CD19"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "Lymphocytes",
                center_norm: [0.71, 0.55],
                radius_px: 48.0,
                events: 4650,
            },
            CytometryClusterSpec {
                id: 2,
                name: "Monocytes",
                center_norm: [0.30, 0.78],
                radius_px: 40.0,
                events: 1920,
            },
        ],
        ground_truth_polygons: &[&[
            [0.60, 0.46],
            [0.72, 0.43],
            [0.82, 0.50],
            [0.81, 0.64],
            [0.68, 0.67],
            [0.60, 0.58],
        ]],
    },
    // 11 (standard): Circulating Plasmablast Panel
    OfflineCytometrySample {
        sample_uuid: "5d93e740-1c82-49b1-92a7-0e64f31b1111",
        panel_code: "PLASMA-B-11",
        cell_type: "Circulating Plasmablast Subset",
        channels: ["CD27-PE", "CD38-APC"],
        fluorophores: ["BV421", "FITC", "PE", "APC"],
        markers: ["CD19", "CD27", "CD38", "CD138"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "CD27hi CD38hi Plasmablasts",
                center_norm: [0.76, 0.76],
                radius_px: 40.0,
                events: 2180,
            },
            CytometryClusterSpec {
                id: 2,
                name: "Resting Memory B-Cells",
                center_norm: [0.46, 0.34],
                radius_px: 38.0,
                events: 3040,
            },
        ],
        ground_truth_polygons: &[&[
            [0.66, 0.67],
            [0.80, 0.65],
            [0.87, 0.75],
            [0.84, 0.86],
            [0.70, 0.86],
            [0.65, 0.76],
        ]],
    },
    // 12 (standard): T-Helper Follicular (Tfh) Subset
    OfflineCytometrySample {
        sample_uuid: "6ea4f851-3d94-42e0-85b9-2f75a42c1212",
        panel_code: "TFH-CXCR5-12",
        cell_type: "T Follicular Helper (CXCR5+ PD-1+) Panel",
        channels: ["CXCR5-BV421", "PD1-PE"],
        fluorophores: ["BV421", "FITC", "PE", "APC"],
        markers: ["CD4", "CXCR5", "PD-1", "ICOS"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "cTfh Cells",
                center_norm: [0.51, 0.56],
                radius_px: 44.0,
                events: 2640,
            },
            CytometryClusterSpec {
                id: 2,
                name: "Non-Tfh CD4+",
                center_norm: [0.22, 0.25],
                radius_px: 46.0,
                events: 5400,
            },
        ],
        ground_truth_polygons: &[&[
            [0.42, 0.47],
            [0.55, 0.45],
            [0.62, 0.55],
            [0.58, 0.66],
            [0.45, 0.66],
            [0.40, 0.56],
        ]],
    },
    // 13 (standard): Gamma-Delta T-Cell Subset
    OfflineCytometrySample {
        sample_uuid: "7fb50962-4ea5-43f1-a6ca-3a86b53d1313",
        panel_code: "GD-TCELL-13",
        cell_type: "Gamma-Delta T-Cell Receptor Panel",
        channels: ["TCRgd-PE", "CD3-APC"],
        fluorophores: ["FITC", "PE", "BV650", "APC"],
        markers: ["CD3", "TCRgd", "Vdelta2", "CD27"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "Vdelta2+ Gamma-Delta",
                center_norm: [0.33, 0.44],
                radius_px: 41.0,
                events: 1970,
            },
            CytometryClusterSpec {
                id: 2,
                name: "Alpha-Beta T-Cells",
                center_norm: [0.76, 0.24],
                radius_px: 52.0,
                events: 6420,
            },
        ],
        ground_truth_polygons: &[&[
            [0.24, 0.35],
            [0.37, 0.34],
            [0.44, 0.42],
            [0.41, 0.54],
            [0.28, 0.54],
            [0.23, 0.44],
        ]],
    },
    // 14 (standard): MAIT Mucosa-Associated Invariant T-Cells
    OfflineCytometrySample {
        sample_uuid: "80c61a73-5fb6-4402-97db-4b97c64e1414",
        panel_code: "MAIT-CD161-14",
        cell_type: "MAIT (CD161++ Va7.2+) T-Cell Panel",
        channels: ["CD161-PE", "TCRVa72-APC"],
        fluorophores: ["BV421", "PE", "PE-Cy7", "APC"],
        markers: ["CD3", "CD8", "CD161", "TCRVa7.2"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "MAIT Cells",
                center_norm: [0.70, 0.41],
                radius_px: 39.0,
                events: 2290,
            },
            CytometryClusterSpec {
                id: 2,
                name: "Conventional CD8+",
                center_norm: [0.25, 0.65],
                radius_px: 48.0,
                events: 4810,
            },
        ],
        ground_truth_polygons: &[&[
            [0.61, 0.32],
            [0.74, 0.30],
            [0.81, 0.39],
            [0.78, 0.50],
            [0.65, 0.51],
            [0.59, 0.42],
        ]],
    },
    // 15 (control): Basophil / Mast Lineage Control Gate
    OfflineCytometrySample {
        sample_uuid: "91d72b84-60c7-4513-88ec-5ca8d75f1515",
        panel_code: "BASO-CTRL-15",
        cell_type: "Basophil & Fc-Epsilon-RI Panel",
        channels: ["CD123-PE", "HLA-DR-APC"],
        fluorophores: ["FITC", "PE", "BV510", "APC"],
        markers: ["CD123", "CD203c", "FceRI", "HLA-DR"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "Basophils",
                center_norm: [0.56, 0.30],
                radius_px: 38.0,
                events: 1520,
            },
            CytometryClusterSpec {
                id: 2,
                name: "HLA-DR+ pDC",
                center_norm: [0.77, 0.72],
                radius_px: 35.0,
                events: 1180,
            },
        ],
        ground_truth_polygons: &[&[
            [0.46, 0.21],
            [0.60, 0.20],
            [0.67, 0.29],
            [0.64, 0.40],
            [0.50, 0.40],
            [0.45, 0.30],
        ]],
    },
    // 16 (standard): Eosinophil Autofluorescence Scatter
    OfflineCytometrySample {
        sample_uuid: "a2e83c95-71d8-4624-b9fd-6db9e8601616",
        panel_code: "EOS-SIGLEC-16",
        cell_type: "Eosinophil Granulocyte Panel",
        channels: ["Siglec8-PE", "SSC-H"],
        fluorophores: ["FITC", "PE", "PerCP", "APC"],
        markers: ["CD45", "CD16", "Siglec-8", "CCR3"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "Eosinophils",
                center_norm: [0.43, 0.74],
                radius_px: 46.0,
                events: 2450,
            },
            CytometryClusterSpec {
                id: 2,
                name: "Neutrophils",
                center_norm: [0.75, 0.46],
                radius_px: 52.0,
                events: 6910,
            },
        ],
        ground_truth_polygons: &[&[
            [0.34, 0.65],
            [0.47, 0.63],
            [0.54, 0.72],
            [0.50, 0.84],
            [0.37, 0.84],
            [0.32, 0.75],
        ]],
    },
    // 17 (standard): Hematopoietic Stem & Progenitor (CD34+)
    OfflineCytometrySample {
        sample_uuid: "b3f94da6-82e9-4735-a01e-7ecaf9711717",
        panel_code: "HSPC-CD34-17",
        cell_type: "Circulating CD34+ Progenitor Panel",
        channels: ["CD34-APC", "CD45-FITC"],
        fluorophores: ["FITC", "PE", "BV421", "APC"],
        markers: ["CD34", "CD45", "CD38", "CD117"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "CD34+ CD45dim Blasts",
                center_norm: [0.28, 0.52],
                radius_px: 36.0,
                events: 1120,
            },
            CytometryClusterSpec {
                id: 2,
                name: "Mature Lymphocytes",
                center_norm: [0.74, 0.30],
                radius_px: 48.0,
                events: 5300,
            },
        ],
        ground_truth_polygons: &[&[
            [0.19, 0.43],
            [0.32, 0.42],
            [0.39, 0.50],
            [0.36, 0.62],
            [0.23, 0.62],
            [0.18, 0.52],
        ]],
    },
    // 18 (standard): Viability / Singlet Discrimination
    OfflineCytometrySample {
        sample_uuid: "c40a5eb7-93fa-4846-812f-8fd00a821818",
        panel_code: "SINGLET-FSC-18",
        cell_type: "PBMC Singlet & Live-Dead Viability",
        channels: ["FSC-A", "FSC-H"],
        fluorophores: ["LiveDead-Aqua", "FITC", "PE", "APC"],
        markers: ["Viability", "CD45", "CD3", "CD14"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "Singlets (Live)",
                center_norm: [0.58, 0.61],
                radius_px: 52.0,
                events: 8340,
            },
            CytometryClusterSpec {
                id: 2,
                name: "Doublets / Aggregates",
                center_norm: [0.78, 0.25],
                radius_px: 32.0,
                events: 880,
            },
        ],
        ground_truth_polygons: &[&[
            [0.47, 0.51],
            [0.62, 0.49],
            [0.70, 0.59],
            [0.67, 0.71],
            [0.52, 0.72],
            [0.46, 0.62],
        ]],
    },
    // 19 (standard): Th1/Th17 Intracellular Cytokine Panel
    OfflineCytometrySample {
        sample_uuid: "d51b6fc8-a40b-4957-9230-9ae11b931919",
        panel_code: "TH17-CYTO-19",
        cell_type: "CD4+ Intracellular Cytokine Panel",
        channels: ["IFNg-FITC", "IL17A-PE"],
        fluorophores: ["FITC", "PE", "BV421", "APC"],
        markers: ["CD4", "IFN-gamma", "IL-17A", "TNF-alpha"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "Th1 (IFNg+)",
                center_norm: [0.68, 0.24],
                radius_px: 39.0,
                events: 2490,
            },
            CytometryClusterSpec {
                id: 2,
                name: "Th17 (IL-17A+)",
                center_norm: [0.25, 0.73],
                radius_px: 35.0,
                events: 1340,
            },
        ],
        ground_truth_polygons: &[&[
            [0.59, 0.16],
            [0.72, 0.14],
            [0.79, 0.23],
            [0.76, 0.34],
            [0.63, 0.34],
            [0.57, 0.25],
        ]],
    },
    // 20 (control): Dual-Population SARS-CoV-2 Spike Tetramer Control
    OfflineCytometrySample {
        sample_uuid: "e62c70d9-b51c-4a68-a341-0bf22ca42020",
        panel_code: "TETRA-CTRL-20",
        cell_type: "Antigen-Specific CD8+ Tetramer Panel",
        channels: ["Tetramer-PE", "CD8-APC"],
        fluorophores: ["BV421", "FITC", "PE", "APC"],
        markers: ["CD3", "CD8", "HLA-A2-Tet", "CD38"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "Tetramer+ CD8+",
                center_norm: [0.72, 0.63],
                radius_px: 41.0,
                events: 1860,
            },
            CytometryClusterSpec {
                id: 2,
                name: "Tetramer- CD8+",
                center_norm: [0.25, 0.29],
                radius_px: 50.0,
                events: 6150,
            },
        ],
        ground_truth_polygons: &[&[
            [0.62, 0.54],
            [0.76, 0.52],
            [0.83, 0.61],
            [0.80, 0.73],
            [0.66, 0.74],
            [0.60, 0.64],
        ]],
    },
    // 21 (standard): Stem-Cell Memory T-Cell (Tscm)
    OfflineCytometrySample {
        sample_uuid: "f73d81ea-c62d-4b79-b452-1c033db52121",
        panel_code: "TSCM-CD95-21",
        cell_type: "Stem-Cell Memory T-Cell (CD95+) Panel",
        channels: ["CD95-PE", "CCR7-BV421"],
        fluorophores: ["BV421", "FITC", "PE", "APC"],
        markers: ["CD45RA", "CCR7", "CD95", "CD27"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "Tscm Subset",
                center_norm: [0.43, 0.31],
                radius_px: 40.0,
                events: 2110,
            },
            CytometryClusterSpec {
                id: 2,
                name: "Effector Memory",
                center_norm: [0.76, 0.72],
                radius_px: 44.0,
                events: 3820,
            },
        ],
        ground_truth_polygons: &[&[
            [0.34, 0.22],
            [0.47, 0.21],
            [0.54, 0.30],
            [0.51, 0.41],
            [0.38, 0.41],
            [0.32, 0.32],
        ]],
    },
    // 22 (standard): Transitional B-Cell Subset
    OfflineCytometrySample {
        sample_uuid: "084e92fb-d73e-4c8a-8563-2d144ec62222",
        panel_code: "BTRANS-CD24-22",
        cell_type: "Transitional B-Cell (CD24hi CD38hi)",
        channels: ["CD24-FITC", "CD38-PE"],
        fluorophores: ["FITC", "PE", "BV421", "APC"],
        markers: ["CD19", "CD24", "CD38", "CD10"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "Transitional B-Cells",
                center_norm: [0.65, 0.77],
                radius_px: 38.0,
                events: 1790,
            },
            CytometryClusterSpec {
                id: 2,
                name: "Mature Naive B-Cells",
                center_norm: [0.27, 0.33],
                radius_px: 45.0,
                events: 4100,
            },
        ],
        ground_truth_polygons: &[&[
            [0.56, 0.68],
            [0.69, 0.66],
            [0.76, 0.75],
            [0.73, 0.87],
            [0.60, 0.87],
            [0.54, 0.78],
        ]],
    },
    // 23 (standard): MDSC Suppressor Myeloid Panel
    OfflineCytometrySample {
        sample_uuid: "195fa30c-e84f-4d9b-9674-3e255fd72323",
        panel_code: "MDSC-CD11B-23",
        cell_type: "Myeloid-Derived Suppressor Cells (M-MDSC)",
        channels: ["CD11b-APC", "HLA-DR-PE"],
        fluorophores: ["FITC", "PE", "BV605", "APC"],
        markers: ["CD11b", "CD33", "CD14", "HLA-DR"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "HLA-DRlo M-MDSC",
                center_norm: [0.31, 0.74],
                radius_px: 43.0,
                events: 2740,
            },
            CytometryClusterSpec {
                id: 2,
                name: "HLA-DRhi Monocytes",
                center_norm: [0.72, 0.35],
                radius_px: 46.0,
                events: 4950,
            },
        ],
        ground_truth_polygons: &[&[
            [0.22, 0.65],
            [0.35, 0.63],
            [0.42, 0.72],
            [0.39, 0.84],
            [0.26, 0.85],
            [0.20, 0.75],
        ]],
    },
    // 24 (standard): Proliferating Ki-67+ Lymphoblast Gate
    OfflineCytometrySample {
        sample_uuid: "2a60b41d-f950-4eac-a785-4f3660e82424",
        panel_code: "KI67-PROLIF-24",
        cell_type: "Proliferating Ki-67+ Lymphoblasts",
        channels: ["Ki67-FITC", "FSC-A"],
        fluorophores: ["FITC", "PE", "PerCP-Cy5.5", "APC"],
        markers: ["Ki-67", "CD3", "CD38", "HLA-DR"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "Ki-67+ Proliferating",
                center_norm: [0.76, 0.44],
                radius_px: 42.0,
                events: 2980,
            },
            CytometryClusterSpec {
                id: 2,
                name: "Resting G0 Lymphocytes",
                center_norm: [0.24, 0.28],
                radius_px: 49.0,
                events: 6410,
            },
        ],
        ground_truth_polygons: &[&[
            [0.67, 0.35],
            [0.80, 0.33],
            [0.87, 0.42],
            [0.84, 0.54],
            [0.71, 0.55],
            [0.65, 0.45],
        ]],
    },
    // 25 (control): Dual-Cluster Cytokine-Activated NK Control Gate
    OfflineCytometrySample {
        sample_uuid: "3b71c52e-0a61-4fbd-b896-504771f92525",
        panel_code: "NK-CTRL-25",
        cell_type: "Cytokine-Activated NK & CD8 Control",
        channels: ["CD69-PE", "Perforin-APC"],
        fluorophores: ["BV421", "FITC", "PE", "APC"],
        markers: ["CD56", "CD69", "Perforin", "CD107a"],
        clusters: &[
            CytometryClusterSpec {
                id: 1,
                name: "CD69+ Perforin+ NK",
                center_norm: [0.49, 0.47],
                radius_px: 45.0,
                events: 3670,
            },
            CytometryClusterSpec {
                id: 2,
                name: "Quiescent NK",
                center_norm: [0.22, 0.22],
                radius_px: 34.0,
                events: 1410,
            },
        ],
        ground_truth_polygons: &[&[
            [0.39, 0.38],
            [0.53, 0.36],
            [0.60, 0.45],
            [0.57, 0.57],
            [0.43, 0.58],
            [0.38, 0.48],
        ]],
    },
];

/// Look up the curated offline dataset record for `task_idx` (mapping `1..=25` directly and
/// wrapping higher indices deterministically across the 25 curated panels).
pub fn offline_dataset_sample(task_idx: i64) -> &'static OfflineCytometrySample {
    let abs = task_idx.unsigned_abs();
    let slot = if abs == 0 {
        0usize
    } else {
        ((abs - 1) % (OFFLINE_FLOW_CYTOMETRY_DATASET.len() as u64)) as usize
    };
    &OFFLINE_FLOW_CYTOMETRY_DATASET[slot]
}

/// Deterministic UUID-v4 identifier backed by the curated offline dataset (`1..=25` use the exact
/// catalog UUID; higher cycles salt the trailing 12 hex digits deterministically).
pub fn sample_uuid_for_index(task_idx: i64) -> String {
    let abs = task_idx.unsigned_abs();
    let entry = offline_dataset_sample(task_idx);
    if abs <= OFFLINE_FLOW_CYTOMETRY_DATASET.len() as u64 && abs > 0 {
        return entry.sample_uuid.to_string();
    }
    let salt = if abs == 0 {
        0x5555_AAAA_1234_u64
    } else {
        let cycle = (abs - 1) / (OFFLINE_FLOW_CYTOMETRY_DATASET.len() as u64);
        cycle.wrapping_mul(0x9E37_79B9_7F4A)
    };
    let prefix = &entry.sample_uuid[..24];
    let tail_val = u64::from_str_radix(&entry.sample_uuid[24..], 16).unwrap_or(0);
    let mixed = (tail_val ^ salt) & 0xFFFF_FFFF_FFFF;
    format!("{prefix}{mixed:012x}")
}

/// Deterministic non-colliding UUID-v4 identifier for tutorial training tasks.
/// Slots `1..=5` preserve the authentic `V24_TRAINING_SAMPLES` UUIDs; slots `>= 6` encode the
/// slot number directly under a dedicated `7f000000-` namespace disjoint from `OFFLINE_FLOW_CYTOMETRY_DATASET`
/// so live tasks (`sample_uuid_for_index`) never collide with training descriptors or assets.
pub fn training_sample_uuid(task_num: i64) -> String {
    if task_num <= 0 {
        return V24_TRAINING_SAMPLES[0].sample_uuid.to_string();
    }
    if let Ok(idx) = usize::try_from(task_num - 1) {
        if let Some(sample) = V24_TRAINING_SAMPLES.get(idx) {
            return sample.sample_uuid.to_string();
        }
    }
    let slot = task_num as u64;
    format!(
        "7f000000-{:04x}-4000-8000-{:012x}",
        (slot >> 48) & 0xFFFF,
        slot & 0xFFFF_FFFF_FFFF
    )
}

/// Invert [`training_sample_uuid`] back to `(slot_number, canonical_uuid)` for any valid slot `>= 1`.
pub fn decode_training_sample_uuid(training_uuid: &str) -> Option<(i64, String)> {
    if let Some((idx, s)) = V24_TRAINING_SAMPLES
        .iter()
        .enumerate()
        .find(|(_, s)| s.sample_uuid == training_uuid)
    {
        return Some(((idx + 1) as i64, s.sample_uuid.to_string()));
    }
    if training_uuid.len() != 36
        || !training_uuid.is_ascii()
        || !training_uuid.starts_with("7f000000-")
        || &training_uuid[13..24] != "-4000-8000-"
    {
        return None;
    }
    let hi = u64::from_str_radix(&training_uuid[9..13], 16).ok()?;
    let lo = u64::from_str_radix(&training_uuid[24..36], 16).ok()?;
    let slot_u64 = (hi << 48) | lo;
    let slot = i64::try_from(slot_u64).ok().filter(|&n| n >= 6)?;
    let canonical = training_sample_uuid(slot);
    (canonical == training_uuid).then_some((slot, canonical))
}

/// Ground-truth normalized `[0.0..=1.0]` gate polygon(s) from the curated offline dataset.
pub fn dataset_reference_polygons(task_idx: i64) -> Vec<Vec<[f64; 2]>> {
    offline_dataset_sample(task_idx)
        .ground_truth_polygons
        .iter()
        .map(|poly| poly.to_vec())
        .collect()
}

/// Offline training URI for tutorial slot `task_num`.
pub fn offline_training_uri(sample_uuid: &str) -> String {
    format!("{OFFLINE_URI_PREFIX}{ACTIVE_PROJECT_ID}/training/{sample_uuid}")
}

/// Offline asset URIs `(image_uri, thumbnail_uri)` for `sample_uuid` under `project_id`.
pub fn offline_asset_uris(project_id: &str, sample_uuid: &str) -> (String, String) {
    (
        format!("{OFFLINE_URI_PREFIX}assets/{project_id}/{sample_uuid}.png"),
        format!("{OFFLINE_URI_PREFIX}assets/{project_id}/{sample_uuid}_thumb.png"),
    )
}

/// Primary target population center from the curated offline sample record for `task_idx`.
#[cfg(test)]
pub fn sample_target_center_norm(task_idx: i64) -> [f64; 2] {
    offline_dataset_sample(task_idx).clusters[0].center_norm
}
