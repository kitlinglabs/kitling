//! Portable package export and import.

use super::*;

#[test]
fn portable_package_export_import_round_trip_strips_machine_state()
-> Result<(), Box<dyn std::error::Error>> {
    fn strings(value: &Value, output: &mut Vec<String>) {
        match value {
            Value::String(text) => output.push(text.clone()),
            Value::Array(values) => values.iter().for_each(|value| strings(value, output)),
            Value::Object(members) => members.values().for_each(|value| strings(value, output)),
            _ => {}
        }
    }

    let source = tempdir()?;
    let project = tempdir()?;
    let service = author(&["portable-resource", "tx-1", "project-1", "tx-2"]);
    let resource =
        service.create_resource(source.path(), skill_input("Portable Skill", "# Portable\n"))?;
    service.add_project(
        source.path(),
        AddProjectInput {
            name: "Local project".into(),
            path: project.path().display().to_string(),
        },
    )?;
    let mut store = LibraryStore::open(source.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    let sources: Vec<domain::resource::NativeSourceRef> =
        serde_json::from_value(serde_json::json!([{
            "id": "source-1",
            "harness": "codex",
            "scope": "user",
            "projectId": null,
            "logicalPath": "skills/local",
            "realPath": "/Users/example/.codex/skills/local",
            "format": "agent-skill",
            "adoptedDigest": "baseline",
            "status": "in-sync"
        }]))?;
    snapshot.resources[0].replace_sources(sources)?;
    store.publish_authoritative_snapshot(&snapshot, "portable-local-state")?;
    drop(store);

    let package_parent = tempdir()?;
    let package = package_parent.path().join("portable-package");
    export_portable_package(source.path(), &package)?;
    let exported = load_portable_snapshot(&package)?;
    assert_eq!(exported.resources.len(), 1);
    assert!(exported.resources[0].sources.is_empty());
    assert!(exported.installation_receipts.is_empty());
    assert!(!package.join("workspace.db").exists());
    let exported_state: Value = serde_json::from_slice(&fs::read(package.join("state.json"))?)?;
    for field in [
        "projects",
        "targets",
        "installations",
        "history",
        "harnesses",
    ] {
        assert_eq!(exported_state[field], serde_json::json!([]), "{field}");
    }
    assert!(
        exported_state["resources"][0]["sources"]
            .as_array()
            .is_some_and(Vec::is_empty)
    );
    let mut texts = Vec::new();
    strings(&exported_state, &mut texts);
    assert!(
        texts.iter().all(|text| !text.starts_with('/')),
        "exported package leaked an absolute path: {texts:?}"
    );
    assert_eq!(
        fs::read(
            package
                .join("resources")
                .join(&resource.id)
                .join("canonical/SKILL.md")
        )?,
        b"# Portable\n"
    );

    let existing_destination = package_parent.path().join("existing");
    fs::create_dir(&existing_destination)?;
    let refused = export_portable_package(source.path(), &existing_destination);
    let unexpected = format!(
        "unexpected portable package destination at {}",
        existing_destination.display()
    );
    assert!(
        matches!(&refused, Err(AuthoringError::RecoveryRequired(message)) if *message == unexpected),
        "{refused:?}"
    );
    Ok(())
}
