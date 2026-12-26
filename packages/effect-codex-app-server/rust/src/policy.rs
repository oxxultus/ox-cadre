use cadre_provider_core::RuntimeMode;
use serde_json::{Value, json};

pub(super) struct Policy(pub RuntimeMode);

impl Policy {
    pub fn reviewer(&self) -> &'static str {
        if self.0 == RuntimeMode::Auto {
            "auto_review"
        } else {
            "user"
        }
    }

    pub fn approvals(&self) -> Value {
        match self.0 {
            // Let Codex run inside the selected sandbox and ask before escalating.
            RuntimeMode::Supervised | RuntimeMode::Edits | RuntimeMode::Auto => json!("on-request"),
            RuntimeMode::Full => {
                json!({"granular":{"mcp_elicitations":true,"request_permissions":false,"rules":false,"sandbox_approval":false,"skill_approval":false}})
            }
        }
    }

    pub fn sandbox(&self) -> Value {
        match self.0 {
            RuntimeMode::Supervised => json!({"type":"readOnly","networkAccess":false}),
            RuntimeMode::Edits | RuntimeMode::Auto => {
                json!({"type":"workspaceWrite","writableRoots":[],
                "networkAccess":false,"excludeSlashTmp":true,"excludeTmpdirEnvVar":true})
            }
            RuntimeMode::Full => json!({"type":"dangerFullAccess"}),
        }
    }

    // A resumed goal can start before turn/start sets the explicit workspace and network limits.
    pub fn load_sandbox(&self) -> &'static str {
        if self.0 == RuntimeMode::Full {
            "danger-full-access"
        } else {
            "read-only"
        }
    }

    fn matches_approval(&self, actual: &Value) -> bool {
        if self.0 != RuntimeMode::Full {
            return actual == &self.approvals();
        }
        let required = &actual["granular"];
        required["mcp_elicitations"] == true
            && required["rules"] == false
            && required["sandbox_approval"] == false
            && ["request_permissions", "skill_approval"]
                .iter()
                .all(|k| required.get(*k).is_none_or(|v| v == false))
    }

    pub fn confirms(&self, reply: &Value) -> bool {
        let sandbox = &reply["sandbox"];
        let matches = if self.0 == RuntimeMode::Full {
            sandbox["type"] == "dangerFullAccess"
        } else {
            sandbox["type"] == "readOnly" && sandbox["networkAccess"] != true
        };
        matches
            && self.matches_approval(&reply["approvalPolicy"])
            && reply["approvalsReviewer"] == self.reviewer()
    }

    pub fn restricted(&self, rules: &Value) -> bool {
        let expected = match self.0 {
            RuntimeMode::Supervised => "read-only",
            RuntimeMode::Edits | RuntimeMode::Auto => "workspace-write",
            RuntimeMode::Full => "danger-full-access",
        };
        let approvals = &rules["allowedApprovalPolicies"];
        let sandboxes = &rules["allowedSandboxModes"];
        (!approvals.is_null()
            && !approvals
                .as_array()
                .is_some_and(|a| a.iter().any(|p| self.matches_approval(p))))
            || (!sandboxes.is_null()
                && !sandboxes
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v == expected)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resumed_goal_cannot_inherit_broader_permissions_than_the_turn() {
        let supervised = Policy(RuntimeMode::Supervised);
        let edited = Policy(RuntimeMode::Edits);
        let auto = Policy(RuntimeMode::Auto);
        let full = Policy(RuntimeMode::Full);
        let rules = json!({"allowedApprovalPolicies":["on-request"],"allowedSandboxModes":["workspace-write"]});
        assert!(!auto.restricted(&rules) && full.restricted(&rules));
        let mut reply = json!({"sandbox":{"type":"readOnly"},"approvalPolicy":"on-request","approvalsReviewer":"user"});
        assert!(supervised.confirms(&reply));
        assert_eq!(supervised.load_sandbox(), "read-only");
        assert_eq!(
            supervised.sandbox(),
            json!({"type":"readOnly","networkAccess":false})
        );
        assert!(supervised.restricted(&rules));
        reply["sandbox"]["networkAccess"] = json!(true);
        assert!(!supervised.confirms(&reply));
        reply["sandbox"] = supervised.sandbox();
        assert!(edited.confirms(&reply) && !auto.confirms(&reply));
        reply["approvalsReviewer"] = json!("auto_review");
        assert!(auto.confirms(&reply));
        assert_eq!(auto.load_sandbox(), "read-only");
        assert_eq!(auto.sandbox()["networkAccess"], false);
        reply["sandbox"] = full.sandbox();
        assert!(!auto.confirms(&reply));
        reply["approvalPolicy"] = full.approvals();
        reply["approvalsReviewer"] = json!("user");
        assert!(full.confirms(&reply));
        reply["approvalPolicy"] = json!("never");
        assert!(!full.confirms(&reply));
    }
}
