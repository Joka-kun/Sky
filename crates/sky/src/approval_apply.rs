// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use crate::apply_plan::Plan;
use crate::artifacts::Package;
use crate::checks::CheckReceipt;
use crate::independent_review::Review;
use crate::json::JsonValue;
use crate::source_actions::{self, ApplyWindow, Outcome};
use crate::workspace::Prepared;

pub struct ApplyReceipt {
    capability: &'static str,

    status: String,
    rollback: String,
    error: Option<String>,
    revision: String,
    contract_digest: String,
    operator_sha256: String,
    package_digest: String,
    review_digest: String,
    acceptance: Vec<CheckReceipt>,
    acceptance_mode: &'static str,
    applied_paths: Vec<String>,
    compensated_paths: Vec<String>,
    indeterminate_paths: Vec<String>,
}

impl ApplyReceipt {
    pub fn status(&self) -> &str {
        &self.status
    }

    pub fn rollback(&self) -> &str {
        &self.rollback
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn revision(&self) -> &str {
        &self.revision
    }

    pub fn to_json_value(&self) -> JsonValue {
        let acceptance_json: Vec<JsonValue> =
            self.acceptance.iter().map(|r| r.to_json_value()).collect();

        let applied_json: Vec<JsonValue> = self
            .applied_paths
            .iter()
            .map(|p| JsonValue::String(p.clone()))
            .collect();

        let compensated_json: Vec<JsonValue> = self
            .compensated_paths
            .iter()
            .map(|p| JsonValue::String(p.clone()))
            .collect();

        let indeterminate_json: Vec<JsonValue> = self
            .indeterminate_paths
            .iter()
            .map(|p| JsonValue::String(p.clone()))
            .collect();

        let error_val = match &self.error {
            Some(err) => JsonValue::String(err.clone()),
            None => JsonValue::Null,
        };

        JsonValue::Object(vec![
            (
                "schema_version".to_string(),
                JsonValue::Number("1".to_string()),
            ),
            (
                "capability".to_string(),
                JsonValue::String(self.capability.to_string()),
            ),
            (
                "stage".to_string(),
                JsonValue::String("operator-apply".to_string()),
            ),
            ("status".to_string(), JsonValue::String(self.status.clone())),
            (
                "acceptance_mode".to_string(),
                JsonValue::String(self.acceptance_mode.to_string()),
            ),
            (
                "rollback".to_string(),
                JsonValue::String(self.rollback.clone()),
            ),
            ("error".to_string(), error_val),
            (
                "revision".to_string(),
                JsonValue::String(self.revision.clone()),
            ),
            (
                "contract_digest".to_string(),
                JsonValue::String(self.contract_digest.clone()),
            ),
            (
                "operator_sha256".to_string(),
                JsonValue::String(self.operator_sha256.clone()),
            ),
            (
                "package_digest".to_string(),
                JsonValue::String(self.package_digest.clone()),
            ),
            (
                "review_digest".to_string(),
                JsonValue::String(self.review_digest.clone()),
            ),
            ("acceptance".to_string(), JsonValue::Array(acceptance_json)),
            ("applied_paths".to_string(), JsonValue::Array(applied_json)),
            (
                "compensated_paths".to_string(),
                JsonValue::Array(compensated_json),
            ),
            (
                "indeterminate_paths".to_string(),
                JsonValue::Array(indeterminate_json),
            ),
        ])
    }
}

pub use crate::approval::Approval;

impl Approval {
    pub fn apply(
        &mut self,
        producer: &mut Prepared,
        package: &Package,
        review: &Review,
    ) -> Result<ApplyReceipt, String> {
        // First operation MUST self.take(producer, package, review), consuming even preflight failure
        let permit = self.take(producer, package, review)?;

        // Then let owned Source Root.lock_apply guard live through all preflight/fresh acceptance/source engine/receipt return;
        // Drop automatically on errors.
        let _guard = producer.state.source.lock_apply()?;

        // Freeze Plan::freeze before protected repeat, missing source change parent fails UNSUPPORTED_APPLY_PARENT before any effects.
        let mut plan = Plan::freeze(producer, package)?;

        // Review.accept_again runs EVERY fresh check while original Source still unchanged;
        // require nonempty typed actual receipts, every passed and exact Plan/package revision.
        // Never use cached producer/review checks or serialized status as success.
        let fresh_receipts = review.accept_again(producer, package)?;
        if fresh_receipts.is_empty() {
            return Err("fresh acceptance receipts are empty".to_string());
        }
        for r in &fresh_receipts {
            if !r.passed() {
                return Err(format!("fresh check '{}' failed", r.id()));
            }
            if r.revision() != plan.revision() || r.revision() != package.revision() {
                return Err(format!(
                    "fresh check '{}' revision mismatch: expected '{}', got '{}'",
                    r.id(),
                    plan.revision(),
                    r.revision()
                ));
            }
        }

        // After fresh accept_again revalidate Permit.verify (binds live package/review/source/operator roots)
        // and Plan.verify_current before first source write; all full original proof APIs only before engine.
        permit.verify(producer, package, review)?;
        plan.verify_current(producer)?;

        // Copy current contract/operator/package/review/revision strings for receipt before effects.
        let contract_digest = producer.authority().digest.clone();
        let operator_sha256 = producer.authority().operator_sha256.clone();
        let package_digest = package.digest().to_string();
        let review_digest = review.digest().to_string();
        let plan_revision = plan.revision().to_string();

        // Execute the approved source plan exactly once.
        // No Prepared/Package/Review/Permit verify or fresh commands after first source attempt;
        // accepted helper owns lifecycle/forward proof/compensation. No source or artifact writes by facade itself.
        // On preflight fail Err string, consumed token and producer still ready/unchanged;
        // engine failure returns Ok honest failed ApplyReceipt.
        let outcome: Outcome = source_actions::execute(producer, &mut plan, None)?;

        Ok(ApplyReceipt {
            capability: crate::checks::LOCAL_CHECK_CAPABILITY,

            status: outcome.status().to_string(),
            rollback: outcome.rollback().to_string(),
            error: outcome.error().map(|s| s.to_string()),
            revision: plan_revision,
            contract_digest,
            operator_sha256,
            package_digest,
            review_digest,
            acceptance: fresh_receipts,
            acceptance_mode: "fresh-before-apply",
            applied_paths: outcome.applied_paths().to_vec(),
            compensated_paths: outcome.compensated_paths().to_vec(),
            indeterminate_paths: outcome.indeterminate_paths().to_vec(),
        })
    }
}

impl Approval {
    pub(crate) fn apply_native_until(
        &mut self,
        producer: &mut Prepared,
        package: &Package,
        review: &Review,
        cancel: &std::sync::atomic::AtomicBool,
        deadline: impl Into<crate::model_client::Deadline>,
        marker: Option<&crate::cancel_marker::CancelMarker>,
    ) -> Result<ApplyReceipt, String> {
        // First operation MUST self.take(producer, package, review), consuming even preflight failure
        let permit = self.take(producer, package, review)?;
        let deadline = deadline.into();

        // Hold the source lock through snapshot acceptance, plan validation and source writes.
        let _guard = producer.state.source.lock_apply()?;

        // Unsupported source parents fail before any source effects.
        let mut plan = Plan::freeze(producer, package)?;

        // The final independent review already tested this immutable snapshot in OCI.
        // Revalidate its exact bytes, authority and typed evidence; do not execute it again.
        let fresh_receipts = review.accept_verified_native(producer, package, cancel)?;
        if fresh_receipts.is_empty() {
            return Err("fresh acceptance receipts are empty".to_string());
        }
        for r in &fresh_receipts {
            if !r.passed() {
                return Err(format!("fresh check '{}' failed", r.id()));
            }
            if r.revision() != plan.revision() || r.revision() != package.revision() {
                return Err(format!(
                    "fresh check '{}' revision mismatch: expected '{}', got '{}'",
                    r.id(),
                    plan.revision(),
                    r.revision()
                ));
            }
        }

        // Bind the held proof to the live package/source/operator and current write plan.
        permit.verify(producer, package, review)?;
        plan.verify_current(producer)?;

        // Copy current contract/operator/package/review/revision strings for receipt before effects.
        let contract_digest = producer.authority().digest.clone();
        let operator_sha256 = producer.authority().operator_sha256.clone();
        let package_digest = package.digest().to_string();
        let review_digest = review.digest().to_string();
        let plan_revision = plan.revision().to_string();

        let window = ApplyWindow {
            cancel,
            deadline,
            marker,
        };
        window.check()?;

        // Execute the approved source plan exactly once.
        // No Prepared/Package/Review/Permit verify or fresh commands after first source attempt;
        // accepted helper owns lifecycle/forward proof/compensation. No source or artifact writes by facade itself.
        // On preflight fail Err string, consumed token and producer still ready/unchanged;
        // engine failure returns Ok honest failed ApplyReceipt.
        let outcome: Outcome = source_actions::execute(producer, &mut plan, Some(window))?;

        Ok(ApplyReceipt {
            capability: "native-rootless-oci",
            status: outcome.status().to_string(),
            rollback: outcome.rollback().to_string(),
            error: outcome.error().map(|s| s.to_string()),
            revision: plan_revision,
            contract_digest,
            operator_sha256,
            package_digest,
            review_digest,
            acceptance: fresh_receipts,
            acceptance_mode: if review
                .receipt()
                .get("verification_origin")
                .and_then(JsonValue::as_str)
                == Some("model-code-verify")
            {
                "verified-model-snapshot"
            } else {
                "verified-review-snapshot"
            },
            applied_paths: outcome.applied_paths().to_vec(),
            compensated_paths: outcome.compensated_paths().to_vec(),
            indeterminate_paths: outcome.indeterminate_paths().to_vec(),
        })
    }
}
