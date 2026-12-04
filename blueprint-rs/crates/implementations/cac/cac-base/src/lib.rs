//! The same free, non-AMA placeholder procedure codes as TypeScript CAC.
//! This provider is deliberately unlicensed and never supplies clinical CPT data.
//!
//! Lookup compares codes in one canonical form, as TypeScript does: whitespace
//! and dots removed, upper case (`proc-001` and ` PROC-001` both find
//! `PROC-001`). The result carries the canonical code. The table is the
//! placeholder list in `MOCK_PROCEDURE_CODES`; anything else, including real CPT
//! codes such as `99213`, is not found. There is no fuzzy match or
//! suggest-from-text operation, in either runtime. Applications that need real codes or suggestions implement
//! [`CodeSetProvider`] over a licensed code set.
#![forbid(unsafe_code)]

#[cfg(feature = "http")]
pub mod http;
use forklaunch_cac_interface::{
    CodeSetDescriptorDto, CodeSetProvider, CodeSetType, ProcedureCodeDto, ProcedureCodeLookupDto,
};
use forklaunch_core::domain::BlueprintResult;
use forklaunch_core::telemetry::OpenTelemetryCollector;

/// The placeholder codes of TypeScript `domain/mockProcedureCodes.ts`.
/// `PROC-999` is recognised but has no coverage or edit rules.
pub const MOCK_PROCEDURE_CODES: [(&str, &str); 12] = [
    ("PROC-001", "Office Visit"),
    ("PROC-002", "Annual Physical Exam"),
    ("PROC-003", "Diagnostic Lab Panel"),
    ("PROC-004", "Blood Pressure Management Visit"),
    ("PROC-005", "Diabetes Management Visit"),
    ("PROC-006", "Behavioral Health Counseling"),
    ("PROC-007", "Pulmonary Function Test"),
    ("PROC-008", "Upper GI Endoscopy"),
    ("PROC-009", "Urinalysis"),
    ("PROC-010", "Wrist X-ray"),
    ("PROC-011", "Leg X-ray"),
    ("PROC-999", "Unmapped Procedure (test fixture)"),
];

/// The canonical form codes are compared in: no dot, no whitespace, upper case
/// (TypeScript `normalizeCode`).
#[must_use]
pub fn normalize_code(code: &str) -> String {
    code.chars()
        .filter(|character| {
            !(character.is_whitespace() || *character == '.' || *character == '\u{feff}')
        })
        .flat_map(char::to_uppercase)
        .collect()
}

pub struct MockProcedureCodeProvider {
    collector: OpenTelemetryCollector,
}

impl MockProcedureCodeProvider {
    #[must_use]
    pub fn new(collector: OpenTelemetryCollector) -> Self {
        Self { collector }
    }
}

impl Default for MockProcedureCodeProvider {
    fn default() -> Self {
        Self::new(OpenTelemetryCollector::new("cac"))
    }
}

impl CodeSetProvider for MockProcedureCodeProvider {
    async fn lookup_procedure_code(
        &self,
        lookup: ProcedureCodeLookupDto,
    ) -> BlueprintResult<Option<ProcedureCodeDto>> {
        self.collector.debug("Looking up mock procedure code", "");
        let normalized = normalize_code(&lookup.code);
        Ok(MOCK_PROCEDURE_CODES
            .iter()
            .find(|(code, _)| *code == normalized)
            .map(|(code, description)| ProcedureCodeDto {
                code: (*code).to_owned(),
                description: (*description).to_owned(),
            }))
    }

    fn describe(&self) -> CodeSetDescriptorDto {
        CodeSetDescriptorDto {
            code_set_type: CodeSetType::Mock,
            licensed: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn lookup_normalizes_codes_and_does_not_invent_licensed_codes() {
        let provider = MockProcedureCodeProvider::default();
        assert_eq!(provider.describe().code_set_type, CodeSetType::Mock);
        assert!(!provider.describe().licensed);
        for code in ["", "unknown", "PROC-012", "PROC001", "99213"] {
            assert!(
                provider
                    .lookup_procedure_code(ProcedureCodeLookupDto {
                        code: code.to_owned()
                    })
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        for (input, code, description) in [
            ("PROC-001", "PROC-001", "Office Visit"),
            ("PROC-002", "PROC-002", "Annual Physical Exam"),
            ("PROC-003", "PROC-003", "Diagnostic Lab Panel"),
            ("proc-001", "PROC-001", "Office Visit"),
            (" PROC-001 ", "PROC-001", "Office Visit"),
            ("PROC.-011", "PROC-011", "Leg X-ray"),
            ("proc-999", "PROC-999", "Unmapped Procedure (test fixture)"),
        ] {
            assert_eq!(
                provider
                    .lookup_procedure_code(ProcedureCodeLookupDto {
                        code: input.to_owned()
                    })
                    .await
                    .unwrap(),
                Some(ProcedureCodeDto {
                    code: code.to_owned(),
                    description: description.to_owned()
                })
            );
        }
    }
}
