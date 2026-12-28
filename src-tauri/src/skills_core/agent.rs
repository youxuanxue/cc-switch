use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::app_config::AppType;
use crate::config::get_home_dir;
use crate::error::AppError;
use crate::services::skill::SkillService;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentToken {
    Claude,
    Cursor,
    Codex,
    Gemini,
    GrokBuild,
    OpenCode,
    Hermes,
    Pi,
    Mcode,
    Kimi,
    Dsh,
    Antigravity,
    Omp,
    Copilot,
    WorkBuddy,
    WorkBuddyAi,
    Codebuddy,
    ZCode,
    Qoder,
    StepCode,
}

impl AgentToken {
    pub fn parse(token: &str) -> Result<Self, AppError> {
        match token {
            "claude" => Ok(Self::Claude),
            "cursor" => Ok(Self::Cursor),
            "claude-cursor" => Err(AppError::InvalidInput(
                "claude-cursor 已废止：请分别使用 --agent claude 与 --agent cursor".into(),
            )),
            "codex" => Ok(Self::Codex),
            "gemini" => Ok(Self::Gemini),
            "grokbuild" => Ok(Self::GrokBuild),
            "opencode" => Ok(Self::OpenCode),
            "hermes" => Ok(Self::Hermes),
            "pi" => Ok(Self::Pi),
            "mcode" => Ok(Self::Mcode),
            "kimi" => Ok(Self::Kimi),
            "dsh" => Ok(Self::Dsh),
            "antigravity" | "agy" => Ok(Self::Antigravity),
            "omp" => Ok(Self::Omp),
            "copilot" => Ok(Self::Copilot),
            "workbuddy" => Ok(Self::WorkBuddy),
            "workbuddy-ai" => Ok(Self::WorkBuddyAi),
            "codebuddy" => Ok(Self::Codebuddy),
            "zcode" => Ok(Self::ZCode),
            "qoder" => Ok(Self::Qoder),
            "stepcode" => Ok(Self::StepCode),
            other => Err(AppError::InvalidInput(format!(
                "未知在用 Agent token: {other}"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Cursor => "cursor",
            Self::Codex => "codex",
            Self::Gemini => "gemini",
            Self::GrokBuild => "grokbuild",
            Self::OpenCode => "opencode",
            Self::Hermes => "hermes",
            Self::Pi => "pi",
            Self::Mcode => "mcode",
            Self::Kimi => "kimi",
            Self::Dsh => "dsh",
            Self::Antigravity => "antigravity",
            Self::Omp => "omp",
            Self::Copilot => "copilot",
            Self::WorkBuddy => "workbuddy",
            Self::WorkBuddyAi => "workbuddy-ai",
            Self::Codebuddy => "codebuddy",
            Self::ZCode => "zcode",
            Self::Qoder => "qoder",
            Self::StepCode => "stepcode",
        }
    }

    pub fn app_type(self) -> Option<AppType> {
        match self {
            Self::Claude => Some(AppType::Claude),
            Self::Cursor => None,
            Self::Codex => Some(AppType::Codex),
            Self::Gemini => Some(AppType::Gemini),
            Self::GrokBuild => Some(AppType::GrokBuild),
            Self::OpenCode => Some(AppType::OpenCode),
            Self::Hermes => Some(AppType::Hermes),
            Self::Pi => Some(AppType::Pi),
            Self::Mcode => Some(AppType::Mcode),
            Self::Kimi => Some(AppType::Kimi),
            Self::Dsh => Some(AppType::Dsh),
            Self::Antigravity => Some(AppType::Agy),
            Self::Omp => Some(AppType::Omp),
            Self::Copilot => Some(AppType::Copilot),
            Self::WorkBuddy => Some(AppType::WorkBuddy),
            Self::WorkBuddyAi => None,
            Self::Codebuddy => Some(AppType::Codebuddy),
            Self::ZCode => Some(AppType::ZCode),
            Self::Qoder => Some(AppType::Qoder),
            Self::StepCode => Some(AppType::StepCode),
        }
    }

    /// Antigravity（agy 1.5.29+ 与桌面版 2.42+）只接受配置目录下的真实目录：
    /// - CLI、桌面版和 IDE 都从共享的 `~/.gemini/config/skills` 读取；
    /// - 指向配置目录外部的 symlink 会触发 agy 的保护边界，技能列得出来但读不了；
    /// - Windows 扫描时跳过 junction / 符号链接（#10422）。
    pub fn requires_copy_projection(self) -> bool {
        matches!(self, Self::Antigravity)
    }

    pub fn projection_root(self) -> Result<PathBuf, AppError> {
        match self {
            Self::Cursor => Ok(cursor_skills_dir()),
            Self::Antigravity => Ok(antigravity_skills_dir()),
            Self::WorkBuddyAi => Ok(get_home_dir().join(".workbuddy-ai").join("skills")),
            other => {
                let app = other
                    .app_type()
                    .expect("non-special token must map to AppType");
                SkillService::get_app_skills_dir(&app).map_err(|e| AppError::Message(e.to_string()))
            }
        }
    }
}

pub fn cursor_skills_dir() -> PathBuf {
    get_home_dir().join(".cursor").join("skills")
}

/// `~/.gemini/config/skills`：CLI、桌面版和 IDE 共享的全局 Skill 目录。
/// 复用 `agy_config::customizations_dir()`，跟随设置里的 Antigravity 配置目录覆盖。
pub fn antigravity_skills_dir() -> PathBuf {
    crate::agy_config::customizations_dir().join("skills")
}

/// Remove a directory symlink without touching its target.
/// Windows directory junctions / `symlink_dir` links must use `remove_dir`;
/// `remove_file` returns Access Denied (OS error 5).
pub fn remove_dir_symlink(path: &Path) -> Result<(), AppError> {
    #[cfg(unix)]
    {
        fs::remove_file(path).map_err(|e| AppError::io(path, e))
    }
    #[cfg(windows)]
    {
        fs::remove_dir(path).map_err(|e| AppError::io(path, e))
    }
}

pub fn sanitize_skill_name(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('/') || trimmed.contains('\\') {
        return Err(AppError::InvalidInput(format!("非法技能名: {raw}")));
    }
    let path = Path::new(trimmed);
    let mut components = path.components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(name)), None) => {
            let normalized = name.to_string_lossy().trim().to_string();
            if normalized.is_empty()
                || normalized == "."
                || normalized == ".."
                || normalized.starts_with('.')
            {
                Err(AppError::InvalidInput(format!("非法技能名: {raw}")))
            } else {
                Ok(normalized)
            }
        }
        _ => Err(AppError::InvalidInput(format!("非法技能名: {raw}"))),
    }
}

pub fn parse_agents(tokens: &[String]) -> Result<Vec<AgentToken>, AppError> {
    let mut out = Vec::new();
    for token in tokens {
        let parsed = AgentToken::parse(token)?;
        if !out.contains(&parsed) {
            out.push(parsed);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stepcode_agent_token_maps_and_resolves_projection_root() {
        let token = AgentToken::parse("stepcode").expect("parse stepcode");
        assert_eq!(token, AgentToken::StepCode);
        assert_eq!(token.as_str(), "stepcode");
        assert_eq!(token.app_type(), Some(AppType::StepCode));

        let expected =
            crate::stepcode_config::get_stepcode_skills_dir().expect("stepcode skills dir");
        assert_eq!(token.projection_root().expect("projection root"), expected);
    }
}
