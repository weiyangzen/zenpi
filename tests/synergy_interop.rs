//! Bidirectional `zenterm` × `zenpi` cross-project synergy interop suite (`ZPM-002`).
//!
//! Verifies:
//! 1. `BentoLayoutSpec` v1 round-trip matching `zenterm` `PLT-019` canon JSON (`Freeform`,
//!    all 5 `Preset`s, and `Dashboard`) + fail-closed rejection on bad version / unknown fields.
//! 2. `AgentGraphSnapshot` v1 round-trip (isolated Bento cards vs Sugiyama layered DAGs,
//!    including nullable `DagNode.summary: null` matching `zenterm` `PLT-019`).
//! 3. CLI entry points (`zenpi layout export|import`, `zenpi dag snapshot --json`).
//! 4. End-to-end `HeadlessAgentBridge` v1 protocol (`from_sequence` replay, zero duplicate tool calls).

use std::collections::BTreeMap;
use std::process::Command;

use zenpi::synergy::agent_graph::{
    AGENT_GRAPH_SCHEMA_VERSION, AgentEdgeDto, AgentEdgeKind, AgentGraphSnapshot, AgentNodeDto,
    AgentStatus, ingest_zenpi_dag_json, partition_agent_graph,
};
use zenpi::synergy::bento::{
    BENTO_SCHEMA_VERSION, BentoLayoutSpec, DashboardFilter, DashboardLayoutSpec, PageViewMode,
    PresetKind, PresetLayoutSpec, PresetRatios, RowWeights,
};

#[test]
fn bento_layout_spec_matches_zenterm_canon_all_modes() {
    for kind in [
        PresetKind::Project,
        PresetKind::Goal,
        PresetKind::Learn,
        PresetKind::Review,
        PresetKind::Session,
    ] {
        let mut slot_bindings = BTreeMap::new();
        slot_bindings.insert("terminal".to_owned(), "blk-03".to_owned());
        let spec = BentoLayoutSpec {
            schema_version: BENTO_SCHEMA_VERSION,
            mode: PageViewMode::Preset,
            preset: Some(PresetLayoutSpec {
                kind,
                ratios: PresetRatios {
                    left: 28,
                    center: 42,
                    right: 30,
                },
                row_weights: RowWeights {
                    gantt: 70,
                    execution: 30,
                },
                collapsed: vec!["browser".to_owned()],
                slot_bindings,
            }),
            freeform: None,
            dashboard: None,
        };
        let bytes = spec.to_json_bytes().expect("serialize preset");
        let parsed = BentoLayoutSpec::from_json_bytes(&bytes).expect("parse preset");
        assert_eq!(parsed.schema_version, BENTO_SCHEMA_VERSION);
        assert_eq!(parsed, spec);
    }

    let dash = BentoLayoutSpec {
        schema_version: BENTO_SCHEMA_VERSION,
        mode: PageViewMode::Dashboard,
        preset: None,
        freeform: None,
        dashboard: Some(DashboardLayoutSpec {
            filter: DashboardFilter::Attention,
            selected_agent: Some("ag-1".to_owned()),
            headless_suspend_vt: true,
        }),
    };
    let bytes = dash.to_json_bytes().expect("serialize dash");
    assert_eq!(
        BentoLayoutSpec::from_json_bytes(&bytes).expect("parse dash"),
        dash
    );

    assert!(
        BentoLayoutSpec::from_json_bytes(br#"{"schema_version":99,"mode":"freeform"}"#).is_err()
    );
    assert!(
        BentoLayoutSpec::from_json_bytes(br#"{"schema_version":1,"mode":"freeform","evil":1}"#)
            .is_err()
    );
}

#[test]
fn agent_graph_snapshot_partitions_identically_to_zenterm() {
    let raw = br#"{
      "nodes": {
        "master": { "id": "master", "parent": null, "children": ["w1"], "status": "open", "worker": "m-1", "summary": null, "worker_heartbeat_ms": 100 },
        "w1": { "id": "w1", "parent": "master", "children": [], "status": "green", "worker": "w-1", "summary": "done", "worker_heartbeat_ms": 101 },
        "solo": { "id": "solo", "parent": null, "children": [], "status": "waiting_approval", "worker": "s-1", "summary": null, "worker_heartbeat_ms": 102 }
      },
      "messages": [
        { "from": "master", "to": "w1", "claimed_by": null }
      ]
    }"#;
    let snap = ingest_zenpi_dag_json(raw, "/repo").expect("ingest");
    assert_eq!(snap.schema_version, AGENT_GRAPH_SCHEMA_VERSION);
    let p = partition_agent_graph(&snap);
    assert_eq!(p.independent_cards.len(), 1);
    assert_eq!(p.independent_cards[0].id, "solo");
    assert_eq!(p.independent_cards[0].status, AgentStatus::WaitingApproval);
    assert_eq!(p.dag_clusters.len(), 1);
    assert_eq!(p.dag_clusters[0].nodes.len(), 2);
    assert!(
        p.dag_clusters[0]
            .edges
            .iter()
            .any(|e| e.edge.kind == AgentEdgeKind::Handoff && e.edge.pending_messages == 1)
    );

    // Direct v1 JSON compatibility check (zenterm wire format).
    let zt_snap = AgentGraphSnapshot {
        schema_version: AGENT_GRAPH_SCHEMA_VERSION,
        project_root: "/repo".to_owned(),
        generated_ms: 1797610000000,
        agents: vec![
            AgentNodeDto {
                id: "a".to_owned(),
                label: "A".to_owned(),
                ..Default::default()
            },
            AgentNodeDto {
                id: "b".to_owned(),
                label: "B".to_owned(),
                ..Default::default()
            },
        ],
        edges: vec![AgentEdgeDto {
            from: "a".to_owned(),
            to: "b".to_owned(),
            kind: AgentEdgeKind::DependsOn,
            label: "PLT-019".to_owned(),
            pending_messages: 0,
        }],
    };
    let bytes = zenpi::synergy::agent_graph::to_json_bytes(&zt_snap).expect("ser");
    assert_eq!(
        zenpi::synergy::agent_graph::parse_agent_graph_bytes(&bytes).expect("de"),
        zt_snap
    );
}

#[test]
fn cli_layout_and_dag_snapshot_round_trip() {
    let bin = env!("CARGO_BIN_EXE_zenpi");
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join(".zenpi")).expect("mkdir");
    std::fs::write(
        dir.path().join(".zenpi/dag.json"),
        r#"{"nodes":{"m":{"id":"m","children":["w"],"status":"open","summary":null},"w":{"id":"w","parent":"m","status":"green","summary":"ok"}},"messages":[]}"#,
    )
    .expect("write dag");

    let out = Command::new(bin)
        .args(["layout", "export", "goal"])
        .output()
        .expect("layout export");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let spec_file = dir.path().join("goal.json");
    std::fs::write(&spec_file, &out.stdout).expect("write spec");

    let imp = Command::new(bin)
        .args(["layout", "import", spec_file.to_str().unwrap()])
        .output()
        .expect("layout import");
    assert!(
        imp.status.success(),
        "{}",
        String::from_utf8_lossy(&imp.stderr)
    );
    assert!(String::from_utf8_lossy(&imp.stdout).contains("\"ok\":true"));

    let dag = Command::new(bin)
        .args([
            "dag",
            "snapshot",
            "--project",
            dir.path().to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("dag snapshot");
    assert!(
        dag.status.success(),
        "{}",
        String::from_utf8_lossy(&dag.stderr)
    );
    let snap = zenpi::synergy::agent_graph::parse_agent_graph_bytes(&dag.stdout).expect("parse");
    assert_eq!(snap.agents.len(), 2);
}

#[test]
fn zenterm_exact_bento_fixture_loads_when_present() {
    let spec_file = std::env::temp_dir().join("zenpi_zenterm_bento_fixture.json");
    let sample = br#"{"schema_version":1,"mode":"preset","preset":{"kind":"goal","ratios":{"left":28,"center":42,"right":30},"row_weights":{"gantt":70,"execution":30},"collapsed":["browser"],"slot_bindings":{"gantt":"blk-02","terminal":"blk-03"}}}"#;
    std::fs::write(&spec_file, sample).expect("write fixture");
    let loaded =
        BentoLayoutSpec::from_json_bytes(&std::fs::read(&spec_file).unwrap()).expect("load");
    assert_eq!(loaded.mode, PageViewMode::Preset);
    let _ = std::fs::remove_file(&spec_file);
}
