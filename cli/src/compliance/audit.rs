use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use clap::{Arg, ArgAction, ArgMatches, Command};
use serde::{Deserialize, Serialize};
use termcolor::{Color, ColorChoice, ColorSpec, StandardStream, WriteColor};

use crate::{
    CliCommand,
    constants::get_platform_management_api_url,
    core::{
        ast::infrastructure::compliance::{
            EntityKey, FieldClassificationsByEntity, RetentionByEntity, scan_all_compliance,
            scan_entity_compliance,
        },
        command::command,
        hmac::AuthMode,
        http_client::post_with_auth,
        static_analysis::route_analyzer,
        validate::require_manifest,
    },
};

#[derive(Debug)]
pub(crate) struct AuditCommand;

impl AuditCommand {
    pub(crate) fn new() -> Self {
        Self
    }
}

impl CliCommand for AuditCommand {
    fn command(&self) -> Command {
        command("audit", "Generate a point-in-time compliance audit report")
            .arg(
                Arg::new("offline")
                    .long("offline")
                    .action(ArgAction::SetTrue)
                    .help("Use cached dependency advisories and keep the audit local"),
            )
            .arg(
                Arg::new("base_path")
                    .short('p')
                    .long("path")
                    .help("The application path"),
            )
            .arg(
                Arg::new("output")
                    .short('o')
                    .long("output")
                    .help("Output file path (JSON). If omitted, prints to terminal."),
            )
            .arg(
                Arg::new("environment").short('e').long("environment").help(
                    "Environment name required for a platform upload (e.g. production, staging)",
                ),
            )
            .arg(
                Arg::new("data_flow")
                    .long("data-flow")
                    .help("Show PCI cardholder data flow diagram (Mermaid)")
                    .action(ArgAction::SetTrue),
            )
            .arg(
                Arg::new("risk_score")
                    .long("risk-score")
                    .help("Show audit readiness (higher is better), risk level and findings")
                    .action(ArgAction::SetTrue),
            )
            .arg(
                Arg::new("dpia")
                    .long("dpia")
                    .help("Show GDPR Data Protection Impact Assessment")
                    .action(ArgAction::SetTrue),
            )
            .arg(
                Arg::new("json")
                    .long("json")
                    .help("Output raw JSON instead of formatted terminal output")
                    .action(ArgAction::SetTrue),
            )
    }

    fn handler(&self, matches: &ArgMatches) -> Result<()> {
        let mut stdout = StandardStream::stdout(ColorChoice::Always);
        let (app_root, manifest) = require_manifest(matches)?;

        let rust_declarations =
            super::rust_artifact::scan(&app_root, &manifest.modules_path, &manifest.projects);
        let offline = matches.get_flag("offline");
        let compliance = manifest.compliance.unwrap_or_default();
        let application_id = manifest.platform_application_id.clone();
        let environment_name = matches.get_one::<String>("environment").cloned();

        let show_data_flow = matches.get_flag("data_flow");
        let show_risk_score = matches.get_flag("risk_score");
        let show_dpia = matches.get_flag("dpia");
        let show_all = !show_data_flow && !show_risk_score && !show_dpia;
        let json_output = matches.get_flag("json");

        // Scan entity compliance data directly from source code
        let modules_path = &manifest.modules_path;
        let modules_path_buf = app_root.join(modules_path);
        let (field_classifications, retention_policies) = scan_all_compliance(&modules_path_buf)
            .unwrap_or_else(|e| {
                let _ = writeln!(
                    stdout,
                    "[WARN] Failed to scan entity compliance metadata: {}",
                    e
                );
                (Default::default(), Default::default())
            });

        // Which module owns each entity, and whether that module actually wires a
        // FieldEncryptor. Encryption at rest is NOT implied by the classification
        // alone: `EncryptedType` falls back to writing plaintext when no encryptor
        // is registered, silently. Without this, the report can only restate the
        // tag it was given.
        let module_ctx = scan_module_encryption_context(&modules_path_buf);

        let mut entities =
            build_entity_reports(&field_classifications, &retention_policies, &module_ctx);
        entities.extend(super::rust_artifact::entity_reports(&rust_declarations));

        // Every route, read from the source: each contract's access level and auth, plus routes
        // registered outside the framework. Exported OpenAPI specs are the fallback for apps
        // whose routes the scan cannot read (the specs carry no access level, only the auth scheme).
        let route_scan = route_analyzer::scan_routes(&modules_path_buf);
        if !route_scan.unreadable.is_empty() {
            let mut stderr = StandardStream::stderr(ColorChoice::Always);
            log_warn!(
                stderr,
                "{} file(s) could not be fully parsed; their routes may be missing: {}",
                route_scan.unreadable.len(),
                route_scan.unreadable.join(", ")
            );
        }
        let mut routes: Vec<RouteReport> = route_scan
            .routes
            .into_iter()
            .map(|r| RouteReport {
                path: r.path,
                method: r.method,
                access: r.access,
                auth: r.auth,
                source: Some(r.source),
                file: Some(r.file),
                line: Some(r.line),
            })
            .collect();
        let mut routes_audited = !routes.is_empty() && route_scan.unreadable.is_empty();
        if routes.is_empty() {
            let (spec_routes, specs_found) = collect_routes_from_openapi(&app_root, modules_path);
            routes = spec_routes;
            routes_audited = specs_found;
            if !specs_found {
                // Write to stderr so stdout stays parseable for --json / --output
                let mut stderr = StandardStream::stderr(ColorChoice::Always);
                log_warn!(
                    stderr,
                    "No routes found in the source or in exported OpenAPI specs."
                );
            }
        }

        // Run offline wiring + sensitive-field checks. When they fail, none of them is listed
        // as run: an empty findings list beside a full check list would read as all passed.
        let (mut local_findings, local_checks) =
            match super::checks::run_local_checks(&modules_path_buf) {
                Ok(findings) => (findings, super::checks::LOCAL_CHECK_IDS.to_vec()),
                Err(e) => {
                    let _ = writeln!(
                        stdout,
                        "[WARN] Failed to run local compliance checks: {}",
                        e
                    );
                    let deps_only: Vec<&'static str> = super::checks::LOCAL_CHECK_IDS
                        .iter()
                        .copied()
                        .filter(|id| id.starts_with("dependency-"))
                        .collect();
                    (Vec::new(), deps_only)
                }
            };
        // Known-vulnerable and malicious packages pinned by the app's lockfiles (OSV).
        local_findings.extend(super::deps::scan(
            &app_root,
            &manifest.app_name,
            if offline {
                super::deps::Lookup::CacheOnly
            } else {
                super::deps::Lookup::Network
            },
        ));

        // The same deterministic scan `compliance audit-tenancy` runs. Best
        // effort: a report that cannot scan is still worth sending, it just
        // carries no tenancy signal rather than a falsely clean one.
        let tenancy = match super::tenancy::TenancySeverities::from_manifest(Some(&compliance))
            .and_then(|severities| super::tenancy::audit_tenancy(&modules_path_buf, &severities))
        {
            Ok(report) => {
                let findings: Vec<TenancySummaryFinding> = report
                    .findings
                    .iter()
                    .map(|f| TenancySummaryFinding {
                        severity: match f.severity {
                            super::tenancy::TenancySeverity::Error => "error".to_string(),
                            super::tenancy::TenancySeverity::Warning => "warning".to_string(),
                        },
                        rule: f.rule.to_string(),
                        file: f.file.clone(),
                        line: f.line,
                        message: f.message.to_string(),
                    })
                    .collect();
                Some(TenancySummary {
                    files_scanned: report.files_scanned,
                    errors: findings.iter().filter(|f| f.severity == "error").count(),
                    warnings: findings.iter().filter(|f| f.severity == "warning").count(),
                    exemptions: report.exemptions.len(),
                    findings,
                })
            }
            Err(e) => {
                let _ = writeln!(stdout, "[WARN] Tenancy scan failed: {}", e);
                None
            }
        };

        // Build the local report
        let report = ComplianceReport {
            rust_declarations,
            local_check_coverage: "TypeScript source and dependency lockfiles; Rust declaration coverage is reported separately",
            generated_at: crate::core::clock::report_now(),
            routes,
            modules: module_ctx.module_reports(),
            entities,
            local_findings,
            local_checks,
            tenancy,
            secrets: SecretsReport {
                declared: compliance.secrets.clone(),
                count: compliance.secrets.len(),
            },
            data_residency: DataResidencyReport {
                allowed_regions: compliance.data_residency.clone(),
            },
        };

        // Try to upload to platform API if credentials are available
        let platform_response = if offline {
            Err(anyhow::anyhow!("Offline audit: platform upload disabled"))
        } else if !report.rust_declarations.projects.is_empty() {
            Err(anyhow::anyhow!(
                "Rust runtime coverage is unverified; platform scoring is not applied to declared-only artifacts"
            ))
        } else {
            upload_to_platform(
                &report,
                application_id.as_deref(),
                environment_name.as_deref(),
            )
        };

        // If --output is specified, write JSON to file
        if let Some(output_path) = matches.get_one::<String>("output") {
            let json = if let Ok(ref resp) = platform_response {
                serde_json::to_string_pretty(resp)
                    .with_context(|| "Failed to serialize platform response")?
            } else {
                serde_json::to_string_pretty(&report)
                    .with_context(|| "Failed to serialize compliance report")?
            };
            fs::write(output_path, &json)
                .with_context(|| format!("Failed to write report to {}", output_path))?;
            log_ok!(stdout, "Compliance report written to {}", output_path);
            return Ok(());
        }

        // JSON mode — raw output
        if json_output {
            let json = if let Ok(ref resp) = platform_response {
                serde_json::to_string_pretty(resp)?
            } else {
                serde_json::to_string_pretty(&report)?
            };
            println!("{}", json);
            return Ok(());
        }

        // Pretty terminal output
        print_header(&mut stdout)?;
        print_summary(&mut stdout, &report, routes_audited)?;
        for project in &report.rust_declarations.projects {
            let count = project
                .declarations
                .as_ref()
                .map_or(0, |a| a.entities.len());
            writeln!(
                stdout,
                "  Rust {}: {} ({} storage declarations; {})",
                project.project, project.status, count, project.artifact
            )?;
            if let Some(message) = project.diagnostic {
                writeln!(stdout, "    {message}")?;
            }
        }
        if !report.rust_declarations.projects.is_empty() {
            writeln!(
                stdout,
                "  Rust encryption, tenant isolation, lifecycle and source freshness remain unverified by this declaration scan."
            )?;
        }

        match &platform_response {
            Ok(resp) => {
                if show_all || show_risk_score {
                    writeln!(stdout)?;
                    print_audit_readiness(
                        &mut stdout,
                        Some(resp.risk_score),
                        &resp.risk_level,
                        "  ",
                    )?;
                    print_scorecard(&mut stdout, resp)?;
                    print_findings(&mut stdout, resp)?;
                }

                print_local_checks(&mut stdout, &report)?;
                print_entities(&mut stdout, &report)?;
                print_routes(&mut stdout, &report)?;

                if (show_all || show_data_flow) && resp.data_flow_diagram.is_some() {
                    print_data_flow(&mut stdout, resp)?;
                }

                if (show_all || show_dpia) && resp.dpia.is_some() {
                    print_dpia(&mut stdout, resp)?;
                }

                writeln!(stdout)?;
                log_ok!(stdout, "Report saved to platform (id: {})", resp.id);
            }
            Err(e) => {
                // Fallback: local-only display
                print_local_checks(&mut stdout, &report)?;
                print_entities(&mut stdout, &report)?;
                print_routes(&mut stdout, &report)?;

                writeln!(stdout)?;
                log_warn!(
                    stdout,
                    "Could not upload to platform: {}. Showing local data only.",
                    e
                );
                if !offline && report.rust_declarations.projects.is_empty() {
                    log_info!(
                        stdout,
                        "For audit readiness, data flow diagrams, and DPIA, log in with `forklaunch login`, set platform_application_id in manifest.toml and pass --environment <name>"
                    );
                }
            }
        }

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Platform upload
// ---------------------------------------------------------------------------

fn upload_to_platform(
    report: &ComplianceReport,
    application_id: Option<&str>,
    environment_name: Option<&str>,
) -> Result<PlatformAuditResponse> {
    let app_id = application_id
        .ok_or_else(|| anyhow::anyhow!("platform_application_id not set in manifest.toml"))?;
    let env_name = environment_name
        .ok_or_else(|| anyhow::anyhow!("--environment flag is required for platform upload"))?;

    let auth_mode = AuthMode::detect();

    let api_url = get_platform_management_api_url();
    let url = if auth_mode.is_hmac() {
        format!(
            "{}/compliance/applications/{}/environments/{}/audit/report",
            api_url, app_id, env_name
        )
    } else {
        format!(
            "{}/compliance/applications/{}/environments/{}/audit/report/user",
            api_url, app_id, env_name
        )
    };

    let body = serde_json::json!({
        "routes": report.routes,
        "modules": report.modules,
        "entities": report.entities,
        "secrets": report.secrets,
        "dataResidency": report.data_residency,
    });

    let response = post_with_auth(&auth_mode, &url, body)?;
    let status = response.status();

    if !status.is_success() {
        let body_text = response
            .text()
            .unwrap_or_else(|_| "unknown error".to_string());
        anyhow::bail!("Platform returned {} — {}", status, body_text);
    }

    let resp: PlatformAuditResponse = response.json()?;
    Ok(resp)
}

// ---------------------------------------------------------------------------
// Pretty print helpers
// ---------------------------------------------------------------------------

fn print_header(out: &mut StandardStream) -> Result<()> {
    writeln!(out)?;
    out.set_color(ColorSpec::new().set_fg(Some(Color::Cyan)).set_bold(true))?;
    writeln!(
        out,
        "╔══════════════════════════════════════════════════════════╗"
    )?;
    writeln!(
        out,
        "║             COMPLIANCE AUDIT REPORT                     ║"
    )?;
    writeln!(
        out,
        "╚══════════════════════════════════════════════════════════╝"
    )?;
    out.reset()?;
    Ok(())
}

fn print_summary(
    out: &mut StandardStream,
    report: &ComplianceReport,
    specs_found: bool,
) -> Result<()> {
    writeln!(out)?;
    out.set_color(ColorSpec::new().set_fg(Some(Color::White)).set_bold(true))?;
    write!(out, "  Generated: ")?;
    out.reset()?;
    writeln!(out, "{}", report.generated_at)?;

    out.set_color(ColorSpec::new().set_fg(Some(Color::White)).set_bold(true))?;
    write!(out, "  Entities:  ")?;
    out.reset()?;
    writeln!(out, "{}", report.entities.len())?;

    out.set_color(ColorSpec::new().set_fg(Some(Color::White)).set_bold(true))?;
    write!(out, "  Routes:    ")?;
    out.reset()?;
    if specs_found {
        writeln!(out, "{}", report.routes.len())?;
    } else {
        write!(out, "{}", report.routes.len())?;
        out.set_color(ColorSpec::new().set_fg(Some(Color::Yellow)))?;
        writeln!(
            out,
            " (none found in the source or in exported OpenAPI specs)"
        )?;
        out.reset()?;
    }

    out.set_color(ColorSpec::new().set_fg(Some(Color::White)).set_bold(true))?;
    write!(out, "  Secrets:   ")?;
    out.reset()?;
    writeln!(out, "{}", report.secrets.count)?;

    out.set_color(ColorSpec::new().set_fg(Some(Color::White)).set_bold(true))?;
    write!(out, "  Regions:   ")?;
    out.reset()?;
    if report.data_residency.allowed_regions.is_empty() {
        writeln!(out, "(none configured)")?;
    } else {
        writeln!(out, "{}", report.data_residency.allowed_regions.join(", "))?;
    }

    Ok(())
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
struct DimensionScores {
    compliance: f64,
    security: f64,
    scale: f64,
    observability: f64,
    governance: f64,
    #[serde(default)]
    coverage: Option<DimensionCoverage>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
struct DimensionCoverage {
    #[serde(default)]
    unscored: Vec<String>,
}

/// Category -> dimensions mapping. Mirrors the platform's
/// `CATEGORY_DIMENSIONS` (the source of truth); unknown categories count
/// against compliance.
fn dims_for_category(category: &str) -> &'static [&'static str] {
    match category {
        "encryption" => &["security", "compliance"],
        "access-control" => &["security", "governance"],
        "tenant-isolation" => &["security", "compliance"],
        "data-retention" => &["compliance", "governance"],
        "multi-az" | "capacity" => &["scale"],
        "alerting" => &["observability"],
        "logging" => &["observability", "governance"],
        "audit" => &["governance", "compliance"],
        "construction" => &["governance"],
        _ => &["compliance"],
    }
}

/// Lowest score a rail can reach from findings alone. A construction
/// failure is an ordinary (critical) governance finding, not a zero.
const MIN_RAIL_SCORE: f64 = 5.0;

/// JavaScript `Math.round`: halves round toward +infinity.
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// `retained` fraction -> 0..100 score with one decimal, floored at
/// `MIN_RAIL_SCORE`. Matches the platform's `clamp`.
fn clamp_rail(retained: f64) -> f64 {
    MIN_RAIL_SCORE.max(js_round(retained * 100.0 * 10.0) / 10.0)
}

/// Client-side port of the platform's `computeDimensionScores` (the shared
/// formula), used when the platform response carries no server-computed
/// dimension scores and by `score --offline`. Findings compound
/// multiplicatively: each finding retains `1 - points/100` of the rail.
fn derive_dimension_scores(findings: &[PlatformFinding]) -> DimensionScores {
    compute_dimension_scores(findings.iter().map(|f| (f.category.as_str(), f.points)))
}

fn compute_dimension_scores<'a>(
    findings: impl IntoIterator<Item = (&'a str, f64)>,
) -> DimensionScores {
    let mut retained: std::collections::HashMap<&str, f64> = [
        ("compliance", 1.0),
        ("security", 1.0),
        ("scale", 1.0),
        ("observability", 1.0),
        ("governance", 1.0),
    ]
    .into_iter()
    .collect();
    let mut touched: std::collections::HashSet<&str> = Default::default();
    for (category, points) in findings {
        let severity = points.clamp(0.0, 100.0) / 100.0;
        for dim in dims_for_category(category) {
            if let Some(r) = retained.get_mut(dim) {
                *r *= 1.0 - severity;
            }
            touched.insert(dim);
        }
    }
    let score = |dim: &str| clamp_rail(retained[dim]);
    DimensionScores {
        compliance: score("compliance"),
        security: score("security"),
        scale: score("scale"),
        observability: score("observability"),
        governance: score("governance"),
        coverage: Some(DimensionCoverage {
            unscored: ["scale", "observability"]
                .iter()
                .filter(|d| !touched.contains(**d))
                .map(|d| d.to_string())
                .collect(),
        }),
    }
}

fn print_scorecard(out: &mut StandardStream, resp: &PlatformAuditResponse) -> Result<()> {
    let scores = resp
        .dimension_scores
        .clone()
        .unwrap_or_else(|| derive_dimension_scores(&resp.findings));

    writeln!(out)?;
    out.set_color(ColorSpec::new().set_fg(Some(Color::White)).set_bold(true))?;
    writeln!(out, "  ── Scorecard ──")?;
    out.reset()?;

    let unscored = scores
        .coverage
        .as_ref()
        .map(|c| c.unscored.clone())
        .unwrap_or_default();
    for (label, value) in [
        ("Compliance", scores.compliance),
        ("Security", scores.security),
        ("Scale", scores.scale),
        ("Observability", scores.observability),
        ("Governance", scores.governance),
    ] {
        let color = if value >= 90.0 {
            Color::Green
        } else if value >= 70.0 {
            Color::Yellow
        } else {
            Color::Red
        };
        write!(out, "  {:<14}", format!("{}:", label))?;
        out.set_color(ColorSpec::new().set_fg(Some(color)).set_bold(true))?;
        write!(out, "{:>5.1}/100", value)?;
        out.reset()?;
        if unscored.iter().any(|d| d.eq_ignore_ascii_case(label)) {
            write!(out, "  (no audit signals yet)")?;
        }
        writeln!(out)?;
    }

    Ok(())
}

fn print_audit_readiness(
    out: &mut impl WriteColor,
    risk_score: Option<f64>,
    risk_level: &str,
    indent: &str,
) -> Result<()> {
    let risk_color = match risk_level {
        "Low" => Color::Green,
        "Medium" => Color::Yellow,
        "High" => Color::Red,
        "Critical" => Color::Magenta,
        _ => Color::White,
    };

    write!(out, "{indent}Audit readiness: ")?;
    if let Some(risk_score) = risk_score.filter(|score| (0.0..=100.0).contains(score)) {
        // Match the platform's display for older audits with fractional risk.
        let readiness = 100.0 - risk_score.round();
        out.set_color(ColorSpec::new().set_fg(Some(risk_color)).set_bold(true))?;
        write!(out, "{readiness}/100")?;
        out.reset()?;
        writeln!(out, " (higher is better)")?;
    } else {
        writeln!(out, "Unavailable")?;
    }

    write!(out, "{indent}Risk level: ")?;
    out.set_color(ColorSpec::new().set_fg(Some(risk_color)).set_bold(true))?;
    writeln!(out, "{risk_level}")?;
    out.reset()?;

    Ok(())
}

fn print_findings(out: &mut StandardStream, resp: &PlatformAuditResponse) -> Result<()> {
    if resp.findings.is_empty() {
        writeln!(out)?;
        out.set_color(ColorSpec::new().set_fg(Some(Color::Green)))?;
        writeln!(out, "  ✓ No findings — all checks passed")?;
        out.reset()?;
        return Ok(());
    }

    writeln!(out)?;
    out.set_color(ColorSpec::new().set_fg(Some(Color::White)).set_bold(true))?;
    writeln!(out, "  ── Findings ({}) ──", resp.findings.len())?;
    out.reset()?;

    for finding in &resp.findings {
        let (icon, color) = match finding.severity.as_str() {
            "critical" => ("✖", Color::Magenta),
            "high" => ("✖", Color::Red),
            "medium" => ("▲", Color::Yellow),
            "low" => ("●", Color::Cyan),
            _ => ("●", Color::White),
        };

        write!(out, "  ")?;
        out.set_color(ColorSpec::new().set_fg(Some(color)).set_bold(true))?;
        write!(out, "{} [{:>8}]", icon, finding.severity.to_uppercase())?;
        out.reset()?;

        out.set_color(ColorSpec::new().set_fg(Some(Color::White)))?;
        write!(out, " [{}]", finding.category)?;
        out.reset()?;

        writeln!(out, " {}", finding.description)?;
    }

    Ok(())
}

fn print_local_checks(out: &mut StandardStream, report: &ComplianceReport) -> Result<()> {
    writeln!(out)?;
    out.set_color(ColorSpec::new().set_fg(Some(Color::White)).set_bold(true))?;
    writeln!(
        out,
        "  ── Local checks ({}) ──",
        report.local_findings.len()
    )?;
    out.reset()?;

    if report.local_findings.is_empty() {
        out.set_color(ColorSpec::new().set_fg(Some(Color::Green)))?;
        writeln!(
            out,
            "  ✓ Tenant isolation, retention/erasure wiring, and field classifications look consistent"
        )?;
        out.reset()?;
        return Ok(());
    }

    for finding in &report.local_findings {
        let (icon, color, label) = match finding.severity {
            super::checks::Severity::Warning => ("▲", Color::Yellow, "WARNING"),
            super::checks::Severity::Info => ("●", Color::Cyan, "REVIEW"),
        };

        write!(out, "  ")?;
        out.set_color(ColorSpec::new().set_fg(Some(color)).set_bold(true))?;
        write!(out, "{} [{:>7}]", icon, label)?;
        out.reset()?;

        out.set_color(ColorSpec::new().set_fg(Some(Color::White)))?;
        write!(
            out,
            " [{}] {}:{}",
            finding.check, finding.project, finding.subject
        )?;
        out.reset()?;

        writeln!(out, " — {}", finding.message)?;
    }

    Ok(())
}

fn print_entities(out: &mut StandardStream, report: &ComplianceReport) -> Result<()> {
    if report.entities.is_empty() {
        return Ok(());
    }

    writeln!(out)?;
    out.set_color(ColorSpec::new().set_fg(Some(Color::White)).set_bold(true))?;
    writeln!(out, "  ── Entity Classifications ──")?;
    out.reset()?;

    // Compute dynamic column width for ENTITY.FIELD based on actual data
    let min_field_width = "ENTITY.FIELD".len();
    let max_field_width = report
        .entities
        .iter()
        .flat_map(|e| {
            e.fields
                .iter()
                .map(move |f| format!("{}.{}", e.name, f.name).len())
        })
        .max()
        .unwrap_or(min_field_width);
    let field_col = max_field_width.max(min_field_width);
    let class_col = 20;
    let enc_col = 12;

    // Table header
    writeln!(
        out,
        "  {:<field_col$} {:<class_col$} {:<enc_col$} {}",
        "ENTITY.FIELD",
        "CLASSIFICATION",
        "ENCRYPTED",
        "STATUS",
        field_col = field_col,
        class_col = class_col,
        enc_col = enc_col,
    )?;
    writeln!(
        out,
        "  {}",
        "─".repeat(field_col + class_col + enc_col + 10)
    )?;

    for entity in &report.entities {
        for field in &entity.fields {
            let classification_color = match field.compliance.as_str() {
                "pci" => Color::Red,
                "phi" => Color::Red,
                "pii" => Color::Yellow,
                _ => Color::Green,
            };

            // Every classified level encrypts, so any of them can be genuinely
            // unprotected — previously this excluded pii, which (together with
            // `encrypted` being derived from the same predicate) made the
            // UNENCRYPTED branch below unreachable.
            let needs_encryption = classification_encrypts(&field.compliance);
            let status = if needs_encryption && field.encrypted {
                ("✓", Color::Green)
            } else if needs_encryption && !field.encrypted {
                ("✖ UNENCRYPTED", Color::Red)
            } else {
                ("—", Color::White)
            };

            write!(
                out,
                "  {:<width$} ",
                format!("{}.{}", entity.name, field.name),
                width = field_col,
            )?;

            out.set_color(ColorSpec::new().set_fg(Some(classification_color)))?;
            write!(
                out,
                "{:<width$} ",
                field.compliance.to_uppercase(),
                width = class_col
            )?;
            out.reset()?;

            write!(
                out,
                "{:<width$} ",
                if field.encrypted { "yes" } else { "no" },
                width = enc_col
            )?;

            out.set_color(ColorSpec::new().set_fg(Some(status.1)))?;
            writeln!(out, "{}", status.0)?;
            out.reset()?;
        }
    }

    Ok(())
}

fn print_routes(out: &mut StandardStream, report: &ComplianceReport) -> Result<()> {
    if report.routes.is_empty() {
        return Ok(());
    }

    writeln!(out)?;
    out.set_color(ColorSpec::new().set_fg(Some(Color::White)).set_bold(true))?;
    writeln!(out, "  ── Route Access Levels ──")?;
    out.reset()?;

    writeln!(
        out,
        "  {:<8} {:<40} {:<18} {}",
        "METHOD", "PATH", "ACCESS", "AUTH"
    )?;
    writeln!(out, "  {}", "─".repeat(88))?;

    for route in &report.routes {
        let outside = route.source == Some(route_analyzer::RouteSource::OutsideFramework);
        let access = if outside {
            "outside framework"
        } else {
            route.access.as_deref().unwrap_or("NONE")
        };
        // Only a contract states an access level, so only a contract can be missing its auth.
        let from_contract = route.source == Some(route_analyzer::RouteSource::Contract);
        let missing_auth = from_contract && access != "public" && route.auth.is_none();
        let access_color = match access {
            _ if missing_auth => Color::Red,
            "public" | "outside framework" => Color::Yellow,
            "authenticated" => Color::Cyan,
            "protected" => Color::Green,
            "internal" => Color::Blue,
            _ => Color::White,
        };

        write!(out, "  {:<8} {:<40} ", route.method, route.path)?;
        out.set_color(ColorSpec::new().set_fg(Some(access_color)))?;
        write!(out, "{:<18} ", access.to_uppercase())?;
        out.reset()?;
        let auth = match (&route.auth, missing_auth) {
            (Some(a), _) => a.split_whitespace().collect::<Vec<_>>().join(" "),
            (None, true) => "MISSING".to_string(),
            (None, false) => "-".to_string(),
        };
        let at = match (&route.file, route.line) {
            (Some(f), Some(l)) => format!("  {}:{}", f, l),
            _ => String::new(),
        };
        writeln!(out, "{}{}", auth.chars().take(36).collect::<String>(), at)?;
    }

    Ok(())
}

fn print_data_flow(out: &mut StandardStream, resp: &PlatformAuditResponse) -> Result<()> {
    if let Some(ref diagram) = resp.data_flow_diagram {
        writeln!(out)?;
        out.set_color(ColorSpec::new().set_fg(Some(Color::White)).set_bold(true))?;
        writeln!(out, "  ── PCI Data Flow Diagram (Mermaid) ──")?;
        out.reset()?;
        writeln!(out)?;
        for line in diagram.lines() {
            out.set_color(ColorSpec::new().set_fg(Some(Color::Cyan)))?;
            writeln!(out, "    {}", line)?;
            out.reset()?;
        }
        writeln!(out)?;
        out.set_color(ColorSpec::new().set_fg(Some(Color::White)).set_dimmed(true))?;
        writeln!(out, "  Paste into https://mermaid.live to render")?;
        out.reset()?;
    }

    Ok(())
}

fn print_dpia(out: &mut impl WriteColor, resp: &PlatformAuditResponse) -> Result<()> {
    if let Some(ref dpia) = resp.dpia {
        writeln!(out)?;
        out.set_color(ColorSpec::new().set_fg(Some(Color::White)).set_bold(true))?;
        writeln!(out, "  ── GDPR Data Protection Impact Assessment ──")?;
        out.reset()?;

        if let Some(inventory) = dpia.get("dataInventory") {
            writeln!(out)?;
            out.set_color(ColorSpec::new().set_fg(Some(Color::White)).set_bold(true))?;
            writeln!(out, "  Data Inventory:")?;
            out.reset()?;

            if let Some(total) = inventory.get("totalEntities") {
                writeln!(out, "    Total entities: {}", total)?;
            }
            if let Some(pii) = inventory.get("totalPiiFields") {
                writeln!(out, "    PII/PHI/PCI fields: {}", pii)?;
            }
        }

        if let Some(assessment) = dpia.get("riskAssessment") {
            writeln!(out)?;
            out.set_color(ColorSpec::new().set_fg(Some(Color::White)).set_bold(true))?;
            writeln!(out, "  Risk Assessment:")?;
            out.reset()?;

            let score = assessment.get("score").and_then(serde_json::Value::as_f64);
            print_audit_readiness(out, score, &resp.risk_level, "    ")?;
            if let Some(findings) = assessment.get("findings") {
                writeln!(out, "    Total findings: {}", findings)?;
            }
            if let Some(critical) = assessment.get("criticalFindings") {
                if critical.as_u64().unwrap_or(0) > 0 {
                    out.set_color(ColorSpec::new().set_fg(Some(Color::Red)))?;
                    writeln!(out, "    Critical findings: {}", critical)?;
                    out.reset()?;
                }
            }
        }

        if let Some(mitigations) = dpia.get("mitigations") {
            writeln!(out)?;
            out.set_color(ColorSpec::new().set_fg(Some(Color::White)).set_bold(true))?;
            writeln!(out, "  Active Mitigations:")?;
            out.reset()?;

            if let Some(obj) = mitigations.as_object() {
                for (key, value) in obj {
                    out.set_color(ColorSpec::new().set_fg(Some(Color::Green)))?;
                    write!(out, "    ✓ ")?;
                    out.reset()?;
                    out.set_color(ColorSpec::new().set_fg(Some(Color::White)).set_bold(true))?;
                    write!(out, "{}: ", format_key(key))?;
                    out.reset()?;
                    writeln!(out, "{}", value.as_str().unwrap_or(""))?;
                }
            }
        }

        if let Some(transfers) = dpia.get("crossBorderTransfers") {
            writeln!(out)?;
            out.set_color(ColorSpec::new().set_fg(Some(Color::White)).set_bold(true))?;
            write!(out, "  Cross-border: ")?;
            out.reset()?;
            writeln!(out, "{}", transfers.as_str().unwrap_or(""))?;
        }
    }

    Ok(())
}

fn format_key(key: &str) -> String {
    // camelCase → Title Case
    let mut result = String::new();
    for (i, ch) in key.chars().enumerate() {
        if ch.is_uppercase() && i > 0 {
            result.push(' ');
            result.push(ch.to_lowercase().next().unwrap_or(ch));
        } else if i == 0 {
            result.push(ch.to_uppercase().next().unwrap_or(ch));
        } else {
            result.push(ch);
        }
    }
    result
}

/// Every entity's classified fields (and whether the owning module really
/// encrypts them) and its retention rule. Shared by `compliance audit` and by
/// `release create`, which attaches it to the release as the field inventory
/// the platform's compliance documents describe.
fn build_entity_reports(
    field_classifications: &FieldClassificationsByEntity,
    retention_policies: &RetentionByEntity,
    module_ctx: &ModuleEncryptionContext,
) -> Vec<EntityReport> {
    // Keyed by (module, entity): two modules that each declare a `Patient`
    // are two tables, and both belong in the report.
    let mut entity_keys: std::collections::BTreeSet<EntityKey> = std::collections::BTreeSet::new();
    entity_keys.extend(field_classifications.keys().cloned());
    entity_keys.extend(retention_policies.keys().cloned());

    entity_keys
        .into_iter()
        .map(|key| {
            let module_protected = module_ctx.module_is_protected(&key.module);
            let mut field_reports: Vec<FieldReport> = field_classifications
                .get(&key)
                .map(|fields| {
                    fields
                        .iter()
                        .map(|(field_name, classification)| {
                            // All three classified levels encrypt (the framework's
                            // `wrapClassified` applies EncryptedType to pii/phi/pci
                            // alike) — but only if the owning module registered an
                            // encryptor.
                            let encrypts = classification_encrypts(classification);
                            let protected = encrypts && module_protected;
                            FieldReport {
                                name: field_name.clone(),
                                compliance: classification.clone(),
                                encrypted: protected,
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            // `field_classifications` is a HashMap, so its fields iterate in a non-deterministic
            // order — sort by name so the report (and `--json`) is byte-stable for the same code.
            field_reports.sort_by(|a, b| a.name.cmp(&b.name));
            let retention = retention_policies.get(&key).map(|r| RetentionReport {
                duration: r.duration.clone(),
                action: r.action.clone(),
                from: r.from.clone(),
            });
            EntityReport {
                module: Some(key.module),
                name: key.entity,
                fields: field_reports,
                retention,
            }
        })
        .collect()
}

/// Scan an application's modules for its field inventory (see
/// `build_entity_reports`).
pub(crate) fn scan_field_inventory(modules_path: &Path) -> Result<Vec<EntityReport>> {
    let (field_classifications, retention_policies) = scan_all_compliance(modules_path)?;
    let module_ctx = scan_module_encryption_context(modules_path);
    Ok(build_entity_reports(
        &field_classifications,
        &retention_policies,
        &module_ctx,
    ))
}

// ---------------------------------------------------------------------------
// Report types
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ComplianceReport {
    rust_declarations: super::rust_artifact::RustDeclarations,
    local_check_coverage: &'static str,
    generated_at: String,
    routes: Vec<RouteReport>,
    /// Per-module encryption wiring. A module here with
    /// `encryptorRegistered: false` and a non-zero classified field count is
    /// storing classified data in plaintext.
    modules: Vec<ModuleReport>,
    entities: Vec<EntityReport>,
    local_findings: Vec<super::checks::LocalFinding>,
    /// Every local check this CLI ran; a listed check with no finding passed.
    local_checks: Vec<&'static str>,
    /// Tenant-binding discipline, from the same deterministic scan as
    /// `compliance audit-tenancy`.
    ///
    /// The server's report card already had a `tenant-isolation` category,
    /// but the only thing feeding it was a SCHEMA check — "this entity has PII
    /// columns and no organizationId". That says nothing about whether the
    /// code ever binds the tenant it has, so every bug in the 2026-09 tenant
    /// remediation passed it: the entities all had their tenant columns, and
    /// the failures were unbound managers, `''` bindings and forks that lost
    /// the encryption context at run time.
    #[serde(skip_serializing_if = "Option::is_none")]
    tenancy: Option<TenancySummary>,
    secrets: SecretsReport,
    data_residency: DataResidencyReport,
}

/// What the tenancy scan found, flattened for the report card. Exemptions are
/// counted but not listed: an allow is a reviewed decision, not a finding.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TenancySummary {
    files_scanned: usize,
    errors: usize,
    warnings: usize,
    exemptions: usize,
    findings: Vec<TenancySummaryFinding>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TenancySummaryFinding {
    severity: String,
    rule: String,
    file: String,
    line: usize,
    message: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RouteReport {
    path: String,
    method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    access: Option<String>,
    /// The contract's auth expression as written, e.g. `jwtAuth(MEMBER_ROLES)`.
    #[serde(skip_serializing_if = "Option::is_none")]
    auth: Option<String>,
    /// `contract` or `outside-framework`; absent for routes read from an OpenAPI spec.
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<route_analyzer::RouteSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<usize>,
}

/// Whether a classification level causes the framework to encrypt the column.
/// `wrapClassified` applies `EncryptedType` to every classified level — pii is
/// NOT an exception (it was previously treated as one, which reported encrypted
/// data as unprotected and could never observe an actually-unprotected field).
fn classification_encrypts(classification: &str) -> bool {
    matches!(classification, "pii" | "phi" | "pci")
}

/// Per-module encryption wiring: entity ownership plus whether the module
/// registers a `FieldEncryptor`.
#[derive(Default)]
struct ModuleEncryptionContext {
    /// module name -> registers a FieldEncryptor
    module_registers_encryptor: HashMap<String, bool>,
    /// module name -> number of classified (pii/phi/pci) fields it declares
    module_classified_fields: HashMap<String, usize>,
}

impl ModuleEncryptionContext {
    /// True when the module wires an encryptor. An unknown module is treated
    /// as unprotected: claiming protection we cannot prove is the failure mode
    /// that made this report untrustworthy in the first place.
    fn module_is_protected(&self, module: &str) -> bool {
        self.module_registers_encryptor
            .get(module)
            .copied()
            .unwrap_or(false)
    }

    /// Serializable per-module view for the report.
    fn module_reports(&self) -> Vec<ModuleReport> {
        let mut out: Vec<ModuleReport> = self
            .module_registers_encryptor
            .iter()
            .map(|(name, registered)| ModuleReport {
                name: name.clone(),
                encryptor_registered: *registered,
                classified_field_count: self
                    .module_classified_fields
                    .get(name)
                    .copied()
                    .unwrap_or(0),
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }
}

/// Detect, per module, whether it registers a FieldEncryptor and how many
/// classified fields it declares. Registration is looked for in the module's mikro-orm config
/// and its DI registrations — the two places the platform wires one.
fn scan_module_encryption_context(modules_path: &Path) -> ModuleEncryptionContext {
    let mut ctx = ModuleEncryptionContext::default();
    let Ok(entries) = fs::read_dir(modules_path) else {
        return ctx;
    };

    for entry in entries.flatten() {
        let project_path = entry.path();
        if !project_path.is_dir() {
            continue;
        }
        let Some(module_name) = project_path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_string())
        else {
            continue;
        };

        let registers = ["mikro-orm.config.ts", "registrations.ts"].iter().any(|f| {
            fs::read_to_string(project_path.join(f))
                .map(|c| c.contains("registerEncryptor"))
                .unwrap_or(false)
        });
        ctx.module_registers_encryptor
            .insert(module_name.clone(), registers);

        let Ok(entities) = scan_entity_compliance(&project_path) else {
            continue;
        };
        for entity in entities {
            let classified = entity
                .field_classifications
                .values()
                .filter(|c| classification_encrypts(c))
                .count();
            *ctx.module_classified_fields
                .entry(module_name.clone())
                .or_insert(0) += classified;
        }
    }

    ctx
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ModuleReport {
    name: String,
    /// The module wires a FieldEncryptor. When false, any classified field it
    /// declares is written to the database in plaintext.
    encryptor_registered: bool,
    /// Classified (pii/phi/pci) fields declared by this module.
    classified_field_count: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EntityReport {
    name: String,
    /// Module that declares this entity — lets a consumer attribute an
    /// unprotected field to the module whose wiring caused it.
    #[serde(skip_serializing_if = "Option::is_none")]
    module: Option<String>,
    pub(crate) fields: Vec<FieldReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retention: Option<RetentionReport>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RetentionReport {
    duration: String,
    action: String,
    /// The date the duration counts from, when it is not `createdAt` (e.g.
    /// `deletedAt`: kept while active, removed after closing). Omitted for the
    /// default, so reports for createdAt policies are unchanged.
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FieldReport {
    name: String,
    compliance: String,
    encrypted: bool,
}

impl EntityReport {
    /// An entity read from a Rust crate's exported declarations, which carry
    /// no retention rule.
    pub(crate) fn declared(name: String, module: String, fields: Vec<FieldReport>) -> Self {
        Self {
            name,
            module: Some(module),
            fields,
            retention: None,
        }
    }
}

impl FieldReport {
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn declared(name: String, compliance: String, encrypted: bool) -> Self {
        Self {
            name,
            compliance,
            encrypted,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SecretsReport {
    declared: Vec<String>,
    count: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DataResidencyReport {
    allowed_regions: Vec<String>,
}

// ---------------------------------------------------------------------------
// Platform response types
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
struct PlatformAuditResponse {
    id: String,
    risk_score: f64,
    risk_level: String,
    findings: Vec<PlatformFinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dimension_scores: Option<DimensionScores>,
    #[serde(skip_serializing_if = "Option::is_none")]
    data_flow_diagram: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dpia: Option<serde_json::Value>,
    created_at: String,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
struct PlatformFinding {
    severity: String,
    category: String,
    description: String,
    points: f64,
}

// ---------------------------------------------------------------------------
// OpenAPI route collection
// ---------------------------------------------------------------------------

/// Attempt to read routes from generated OpenAPI specs.
/// Returns the routes and whether any spec files were found at all.
fn collect_routes_from_openapi(app_root: &Path, modules_path: &str) -> (Vec<RouteReport>, bool) {
    let mut routes = Vec::new();
    let mut specs_found = false;

    let mut spec_paths: Vec<PathBuf> = vec![
        app_root.join("openapi.json"),
        app_root.join("docs").join("openapi.json"),
    ];

    // Specs written by `forklaunch openapi export`: each service's registered
    // OpenAPI artifact (its SDK folder), else the legacy
    // .forklaunch/openapi/<service>/openapi.json location.
    let mut registered = std::collections::BTreeSet::new();
    if let Some(manifest) = fs::read_to_string(app_root.join(".forklaunch/manifest.toml"))
        .ok()
        .and_then(|content| toml::from_str::<toml::Value>(&content).ok())
    {
        for project in manifest
            .get("projects")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
        {
            let (Some(name), Some(path)) = (
                project.get("name").and_then(toml::Value::as_str),
                crate::core::artifact_paths::project_path(
                    project,
                    crate::core::artifact_paths::Artifact::OpenApi,
                ),
            ) else {
                continue;
            };
            let path = app_root.join(path);
            if path.is_file() {
                registered.insert(name.to_owned());
                spec_paths.push(path);
            }
        }
    }
    if let Ok(entries) = fs::read_dir(app_root.join(".forklaunch").join("openapi")) {
        for entry in entries.flatten() {
            if !registered.contains(entry.file_name().to_string_lossy().as_ref()) {
                spec_paths.push(entry.path().join("openapi.json"));
            }
        }
    }

    // Search in <modules_path>/*/openapi.json (e.g., src/modules or modules)
    if let Ok(entries) = fs::read_dir(app_root.join(modules_path)) {
        for entry in entries.flatten() {
            spec_paths.push(entry.path().join("openapi.json"));
        }
    }

    for spec_path in &spec_paths {
        if spec_path.exists() {
            specs_found = true;
            if let Ok(spec_routes) = parse_openapi_routes(spec_path) {
                routes.extend(spec_routes);
            }
        }
    }

    (routes, specs_found)
}

fn parse_openapi_routes(path: &Path) -> Result<Vec<RouteReport>> {
    let content = fs::read_to_string(path)?;
    let spec: serde_json::Value = serde_json::from_str(&content)?;

    let mut routes = Vec::new();

    if let Some(paths) = spec.get("paths").and_then(|p| p.as_object()) {
        for (path_str, methods) in paths {
            if let Some(methods_obj) = methods.as_object() {
                for (method, operation) in methods_obj {
                    // Skip non-HTTP methods (e.g., "parameters")
                    let http_methods = ["get", "post", "put", "patch", "delete", "head", "options"];
                    if !http_methods.contains(&method.as_str()) {
                        continue;
                    }

                    // Try to extract access level from security or x-access extension
                    let access = operation
                        .get("x-access")
                        .and_then(|v| v.as_str())
                        .map(String::from);

                    // An operation's own `security` overrides the document's; an empty list
                    // (`security: []`) turns authentication off for that operation.
                    let security = operation.get("security").or_else(|| spec.get("security"));
                    let auth = security
                        .and_then(|s| s.as_array())
                        .filter(|a| !a.is_empty())
                        .map(|a| serde_json::Value::Array(a.clone()).to_string());
                    routes.push(RouteReport {
                        path: path_str.clone(),
                        method: method.to_uppercase(),
                        access,
                        auth,
                        source: None,
                        file: None,
                        line: None,
                    });
                }
            }
        }
    }

    Ok(routes)
}

#[cfg(test)]
mod audit_readiness_tests {
    use super::*;

    #[test]
    fn terminal_inverts_risk_without_changing_platform_json() {
        for (risk, level, readiness) in [
            (0.0, "Low", 100),
            (12.5, "Medium", 87),
            (37.0, "High", 63),
            (100.0, "Critical", 0),
        ] {
            let original = serde_json::json!({
                "id": "audit",
                "riskScore": risk,
                "riskLevel": level,
                "dpia": {"riskAssessment": {"score": risk}},
                "findings": [],
                "createdAt": "2026-12-13T00:00:00Z"
            });
            let response: PlatformAuditResponse = serde_json::from_value(original.clone()).unwrap();
            let mut summary = termcolor::Buffer::no_color();
            print_audit_readiness(
                &mut summary,
                Some(response.risk_score),
                &response.risk_level,
                "  ",
            )
            .unwrap();
            let mut dpia = termcolor::Buffer::no_color();
            print_dpia(&mut dpia, &response).unwrap();
            for out in [summary, dpia] {
                let text = std::str::from_utf8(out.as_slice()).unwrap();
                assert!(text.contains(&format!(
                    "Audit readiness: {readiness}/100 (higher is better)"
                )));
                assert!(text.contains(&format!("Risk level: {level}")));
                assert!(!text.contains("Risk score:"));
            }
            assert_eq!(serde_json::to_value(&response).unwrap(), original);
        }
    }

    #[test]
    fn dpia_without_a_numeric_score_shows_unavailable() {
        for assessment in [
            serde_json::json!({}),
            serde_json::json!({"score": null}),
            serde_json::json!({"score": "invalid"}),
        ] {
            let response: PlatformAuditResponse = serde_json::from_value(serde_json::json!({
                "id": "audit",
                "riskScore": 37,
                "riskLevel": "High",
                "dpia": {"riskAssessment": assessment},
                "findings": [],
                "createdAt": "2026-12-13T00:00:00Z"
            }))
            .unwrap();
            let mut out = termcolor::Buffer::no_color();
            print_dpia(&mut out, &response).unwrap();
            let text = std::str::from_utf8(out.as_slice()).unwrap();
            assert!(text.contains("Audit readiness: Unavailable"));
            assert!(!text.contains("/100"));
        }
    }

    #[test]
    fn invalid_risk_has_no_readiness_score() {
        for risk in [-0.1, 100.1, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut out = termcolor::Buffer::no_color();
            print_audit_readiness(&mut out, Some(risk), "Unknown", "  ").unwrap();
            let text = std::str::from_utf8(out.as_slice()).unwrap();
            assert!(text.contains("Audit readiness: Unavailable"));
            assert!(!text.contains("/100"));
        }
    }

    #[test]
    fn risk_score_flag_still_selects_the_audit_summary() {
        let matches = AuditCommand::new()
            .command()
            .version(env!("CARGO_PKG_VERSION"))
            .try_get_matches_from(["audit", "--risk-score"])
            .unwrap();
        assert!(matches.get_flag("risk_score"));
    }
}

#[cfg(test)]
mod dimension_score_tests {
    use super::*;

    #[derive(Deserialize)]
    struct Vectors {
        cases: Vec<Case>,
    }
    #[derive(Deserialize)]
    struct Case {
        name: String,
        findings: Vec<VectorFinding>,
        expect: Expect,
    }
    #[derive(Deserialize)]
    struct VectorFinding {
        category: String,
        points: f64,
    }
    #[derive(Deserialize)]
    struct Expect {
        compliance: f64,
        security: f64,
        scale: f64,
        observability: f64,
        governance: f64,
        unscored: Vec<String>,
    }

    #[test]
    fn dimension_scores_match_platform_golden_vectors() {
        let vectors: Vectors =
            serde_json::from_str(include_str!("dimension-scores.vectors.json")).unwrap();
        assert!(!vectors.cases.is_empty());
        for case in vectors.cases {
            let findings: Vec<PlatformFinding> = case
                .findings
                .iter()
                .map(|f| PlatformFinding {
                    severity: "medium".into(),
                    category: f.category.clone(),
                    description: String::new(),
                    points: f.points,
                })
                .collect();
            let got = derive_dimension_scores(&findings);
            let e = &case.expect;
            for (dim, g, want) in [
                ("compliance", got.compliance, e.compliance),
                ("security", got.security, e.security),
                ("scale", got.scale, e.scale),
                ("observability", got.observability, e.observability),
                ("governance", got.governance, e.governance),
            ] {
                assert_eq!(g, want, "case {:?}: {}", case.name, dim);
            }
            assert_eq!(
                got.coverage.map(|c| c.unscored).unwrap_or_default(),
                e.unscored,
                "case {:?}: unscored",
                case.name
            );
        }
    }

    #[test]
    fn js_round_rounds_halves_up() {
        assert_eq!(js_round(0.5), 1.0);
        assert_eq!(js_round(-0.5), 0.0);
        assert_eq!(js_round(2.5), 3.0);
        assert_eq!(js_round(-2.5), -2.0);
    }
}

#[cfg(test)]
mod retention_from_tests {
    use std::fs::{create_dir_all, write};

    use tempfile::TempDir;

    use super::*;

    /// An entity that keeps rows while active and removes them after closing
    /// (`retention.from`) declares retention: the field inventory carries the
    /// policy, which is what the report card's `audit-entity-without-retention`
    /// check reads, so the entity no longer counts as having none.
    #[test]
    fn inventory_reports_retention_counted_from_another_field() {
        let temp = TempDir::new().unwrap();
        let entities = temp.path().join("iam").join("persistence").join("entities");
        create_dir_all(&entities).unwrap();
        write(
            entities.join("user.entity.ts"),
            r#"
            export const User = defineComplianceEntity({
                name: 'User',
                retention: { duration: RetentionDuration.days(30), action: 'delete', from: 'deletedAt' },
                properties: {
                    ...sqlBaseProperties,
                    email: fp.string().unique().compliance('pii'),
                    deletedAt: fp.datetime().nullable().compliance('none')
                }
            });
            export const Session = defineComplianceEntity({
                name: 'Session',
                retention: { duration: 'P90D', action: 'delete' },
                properties: { ...sqlBaseProperties, ip: fp.string().compliance('pii') }
            });
            "#,
        )
        .unwrap();

        let inventory = scan_field_inventory(temp.path()).unwrap();
        let json = serde_json::to_value(&inventory).unwrap();
        let by_name = |name: &str| {
            json.as_array()
                .unwrap()
                .iter()
                .find(|entity| entity["name"] == name)
                .unwrap()
                .clone()
        };
        assert_eq!(
            by_name("User")["retention"],
            serde_json::json!({ "duration": "P30D", "action": "delete", "from": "deletedAt" })
        );
        // The default (createdAt) policy serializes exactly as before.
        assert_eq!(
            by_name("Session")["retention"],
            serde_json::json!({ "duration": "P90D", "action": "delete" })
        );
    }
}
