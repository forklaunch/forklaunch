//! `forklaunch compliance scan` — what this code stores, read from the source
//! and nothing else: the regulated fields of each entity (classification,
//! encryption, retention) and every cache and object-store write.
//!
//! It is the same scan a release carries. Run on its own it reads no account,
//! contacts no service and executes none of the application's code, so the
//! platform can run it against the commit an environment is running when that
//! release was created before releases carried a scan.

use std::path::Path;

use anyhow::Result;
use clap::{Arg, ArgAction, ArgMatches, Command};
use serde::Serialize;

use crate::{
    CliCommand,
    core::{
        command::command, static_analysis::storage_analyzer::StorageUsage,
        validate::require_manifest,
    },
};

/// A release's regulated fields and storage use, scanned from its source.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FieldInventory {
    pub(crate) generated_at: String,
    pub(crate) entities: Vec<super::audit::EntityReport>,
    /// Cache and object-store writes found in the code: what each service keeps in a
    /// cache (and for how long) or a bucket, and whether it is encrypted per tenant.
    pub(crate) storage: Vec<StorageUsage>,
}

/// `rust` is the application's exported Rust declarations (see
/// `rust_artifact::scan`); their classified fields join the entities read from
/// TypeScript source.
pub(crate) fn scan_field_inventory(
    modules_path: &Path,
    rust: &super::rust_artifact::RustDeclarations,
) -> Result<FieldInventory> {
    let mut entities = super::audit::scan_field_inventory(modules_path)?;
    entities.extend(super::rust_artifact::entity_reports(rust));
    Ok(FieldInventory {
        generated_at: crate::core::clock::report_now(),
        entities,
        storage: crate::core::static_analysis::storage_analyzer::scan_storage_usage(modules_path),
    })
}

#[derive(Debug)]
pub(crate) struct ScanCommand;

impl CliCommand for ScanCommand {
    fn command(&self) -> Command {
        command(
            "scan",
            "Scan this code for the data it stores: regulated fields, and cache and object-store writes. Reads source only; needs no login",
        )
        .arg(
            Arg::new("base_path")
                .short('p')
                .long("path")
                .help("Path to application root (optional)"),
        )
        .arg(
            Arg::new("output")
                .short('o')
                .long("output")
                .value_name("FILE")
                .help("Write the scan as JSON to this file instead of printing it"),
        )
        .arg(
            Arg::new("json")
                .long("json")
                .action(ArgAction::SetTrue)
                .help("Print the scan as JSON, in the shape a release carries"),
        )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        let (app_root, manifest) = require_manifest(matches)?;
        let rust =
            super::rust_artifact::scan(&app_root, &manifest.modules_path, &manifest.projects);
        let inventory = scan_field_inventory(&app_root.join(&manifest.modules_path), &rust)?;
        if let Some(output) = matches.get_one::<String>("output") {
            std::fs::write(output, serde_json::to_string(&inventory)?)?;
            return Ok(());
        }
        if matches.get_flag("json") {
            println!("{}", serde_json::to_string(&inventory)?);
            return Ok(());
        }
        let fields: usize = inventory.entities.iter().map(|e| e.fields.len()).sum();
        println!(
            "{} entities with {} classified fields; {} cache or object-store writes.",
            inventory.entities.len(),
            fields,
            inventory.storage.len()
        );
        println!("Run with --json for the full scan.");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_definition_is_valid() {
        ScanCommand.command().version("0.0.0-test").debug_assert();
    }

    #[test]
    fn scan_has_the_shape_a_release_carries() {
        let dir = tempfile::tempdir().unwrap();
        let inventory = scan_field_inventory(dir.path(), &Default::default()).unwrap();
        let json = serde_json::to_value(&inventory).unwrap();
        assert!(json["generatedAt"].is_string());
        assert!(json["entities"].is_array());
        assert!(json["storage"].is_array());
    }

    /// Two services that each declare a `Patient` both reach the release's
    /// field inventory, each attributed to its own module with its own fields
    /// and encryption. Keyed by bare name, one replaced the other depending on
    /// directory order, and a whole service's regulated fields went missing
    /// from the documents built from the inventory.
    #[test]
    fn same_entity_name_in_two_modules_is_kept_per_module() {
        let dir = tempfile::tempdir().unwrap();
        for (module, body, registers) in [
            (
                "cac",
                "export const Patient = defineComplianceEntity({ name: 'Patient', properties: { id: fp.uuid().primary().compliance('none'), ssn: fp.string().compliance('phi') } });",
                true,
            ),
            (
                "visits",
                "export const Patient = defineComplianceEntity({ name: 'Patient', properties: { id: fp.uuid().primary().compliance('none'), notes: fp.string().compliance('phi') } });",
                false,
            ),
        ] {
            let entities = dir.path().join(module).join("persistence").join("entities");
            std::fs::create_dir_all(&entities).unwrap();
            std::fs::write(entities.join("patient.entity.ts"), body).unwrap();
            if registers {
                std::fs::write(
                    dir.path().join(module).join("registrations.ts"),
                    "registerEncryptor(encryptor);",
                )
                .unwrap();
            }
        }

        let inventory = scan_field_inventory(dir.path(), &Default::default()).unwrap();
        let json = serde_json::to_value(&inventory).unwrap();
        let patients: Vec<_> = json["entities"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["name"] == "Patient")
            .collect();
        assert_eq!(patients.len(), 2, "{json}");
        let field = |entity: &serde_json::Value, name: &str| {
            entity["fields"]
                .as_array()
                .unwrap()
                .iter()
                .find(|f| f["name"] == name)
                .cloned()
        };
        assert_eq!(patients[0]["module"], "cac");
        assert_eq!(field(patients[0], "ssn").unwrap()["encrypted"], true);
        assert!(field(patients[0], "notes").is_none());
        assert_eq!(patients[1]["module"], "visits");
        // visits wires no encryptor, so its field is reported unencrypted even
        // though cac's same-named entity is protected.
        assert_eq!(field(patients[1], "notes").unwrap()["encrypted"], false);
        assert!(field(patients[1], "ssn").is_none());
    }
}
