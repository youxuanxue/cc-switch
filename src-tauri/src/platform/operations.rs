//! Fixed PlatformService operation registry.
//!
//! Operations are code-owned capabilities, never command lines. Callers cannot
//! register operations or tighten/loosen declarations at runtime.

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    R0,
    R3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalRequirement {
    None,
    ManualPlan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct OperationDescriptor {
    pub id: &'static str,
    pub risk: Risk,
    pub approval: ApprovalRequirement,
    pub executable: bool,
    pub enabled: bool,
}

pub const PROFILE_RESTORE: &str = "profile.restore";
pub const PROJECT_APPLY: &str = "project.apply";
pub const HOST_CLEAN_DOCTOR: &str = "host-clean.doctor";
pub const HOST_CLEAN_APPLY: &str = "host-clean.apply";

pub const REGISTRY: &[OperationDescriptor] = &[
    OperationDescriptor {
        id: PROFILE_RESTORE,
        risk: Risk::R3,
        approval: ApprovalRequirement::ManualPlan,
        executable: true,
        enabled: true,
    },
    OperationDescriptor {
        id: PROJECT_APPLY,
        risk: Risk::R3,
        approval: ApprovalRequirement::ManualPlan,
        executable: true,
        enabled: true,
    },
    OperationDescriptor {
        id: HOST_CLEAN_DOCTOR,
        risk: Risk::R0,
        approval: ApprovalRequirement::None,
        executable: false,
        enabled: true,
    },
    OperationDescriptor {
        id: HOST_CLEAN_APPLY,
        risk: Risk::R3,
        approval: ApprovalRequirement::ManualPlan,
        executable: false,
        enabled: false,
    },
];

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RegistryError {
    #[error("unknown platform operation: {0}")]
    Unknown(String),
    #[error("platform operation is disabled: {0}")]
    Disabled(String),
}

pub fn require_enabled(id: &str) -> Result<&'static OperationDescriptor, RegistryError> {
    let descriptor = REGISTRY
        .iter()
        .find(|descriptor| descriptor.id == id)
        .ok_or_else(|| RegistryError::Unknown(id.to_owned()))?;
    if !descriptor.enabled {
        return Err(RegistryError::Disabled(id.to_owned()));
    }
    Ok(descriptor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_is_fixed_and_host_clean_apply_is_always_disabled() {
        assert!(require_enabled("host-clean.doctor").is_ok());
        assert_eq!(
            require_enabled(HOST_CLEAN_APPLY),
            Err(RegistryError::Disabled(HOST_CLEAN_APPLY.into()))
        );
        assert!(matches!(
            require_enabled("sh -c arbitrary"),
            Err(RegistryError::Unknown(_))
        ));
        assert!(REGISTRY.iter().all(|operation| !operation.executable
            || operation.approval == ApprovalRequirement::ManualPlan));
    }
}
