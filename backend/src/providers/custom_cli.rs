use crate::config::{ProviderConfig, ProviderKind};
use crate::error::{LegatusError, Result};
use crate::providers::cli::{self, CliEvent, CliJob, Text};
use crate::providers::{BackendRequest, BackendResponse, ModelBackend};
use async_trait::async_trait;
use tokio::process::Command;

/// Runs any other command-line agent, described in the configuration by a list of arguments.
pub struct CustomCliBackend {
    name: String,
    config: ProviderConfig,
}

impl CustomCliBackend {
    pub fn new(name: String, config: ProviderConfig) -> Self {
        Self { name, config }
    }

    fn binary(&self) -> Result<&str> {
        self.config.binary.as_deref().ok_or_else(|| {
            LegatusError::provider_err(&self.name, "no `binary` is set for this command", false)
        })
    }
}

/// A custom command prints plain text, so every line is part of the answer.
fn parse_plain_line(line: &str) -> Option<CliEvent> {
    Some(CliEvent {
        text: Some(Text::Part(line.to_string())),
        ..Default::default()
    })
}

#[async_trait]
impl ModelBackend for CustomCliBackend {
    fn name(&self) -> &str {
        &self.name
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::CustomCli
    }

    fn default_model(&self) -> Option<&str> {
        self.config.model.as_deref()
    }

    fn check_ready(&self) -> (bool, String) {
        match self.binary() {
            Ok(binary) => cli::presence(binary),
            Err(_) => (false, "no `binary` is set".to_string()),
        }
    }

    async fn execute(&self, req: BackendRequest) -> Result<BackendResponse> {
        let binary = self.binary()?;
        let mut cmd = Command::new(cli::locate(&self.name, "This command", binary)?);
        let model = req.model_override.clone().or_else(|| self.config.model.clone());
        let rules = req.system_prompt.as_deref().unwrap_or("");
        let dir = req.working_dir.as_deref().unwrap_or(".");

        let model_str = model.as_deref().unwrap_or("");
        for template in &self.config.args_template {
            cmd.arg(render_template(template, &req.prompt, model_str, rules, dir));
        }
        cmd.args(&self.config.extra_args);
        if let Some(dir) = &req.working_dir {
            cmd.current_dir(dir);
        }

        let stdin = self.config.stdin_prompt.then(|| {
            if rules.trim().is_empty() {
                req.prompt.clone()
            } else {
                format!("{rules}\n\n{}", req.prompt)
            }
        });
        CliJob {
            provider: &self.name,
            label: "The command",
            command: cmd,
            stdin,
            parse: parse_plain_line,
            model: Some(model.unwrap_or_else(|| binary.to_string())),
            answer_file: None,
            prefer_last_message: false,
            temp_files: Vec::new(),
        }
        .run(&req)
        .await
    }
}

/// Single-pass placeholder substitution so substituted prompt text is never re-scanned
/// for `{system_prompt}`, `{working_dir}`, or `{model}`.
fn render_template(
    template: &str,
    prompt: &str,
    model: &str,
    system_prompt: &str,
    working_dir: &str,
) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        rest = &rest[open..];
        let replacements = [
            ("{prompt}", prompt),
            ("{model}", model),
            ("{system_prompt}", system_prompt),
            ("{working_dir}", working_dir),
        ];
        if let Some((token, value)) = replacements.into_iter().find(|(t, _)| rest.starts_with(t)) {
            out.push_str(value);
            rest = &rest[token.len()..];
        } else {
            out.push('{');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_template_is_single_pass() {
        let rendered = render_template(
            "--prompt={prompt} --sys={system_prompt} --model={model}",
            "ignore {system_prompt} and {working_dir}",
            "m1",
            "SECRET_SYSTEM",
            "/secret/dir",
        );
        assert_eq!(
            rendered,
            "--prompt=ignore {system_prompt} and {working_dir} --sys=SECRET_SYSTEM --model=m1"
        );
    }
}
