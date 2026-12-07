//! Workflow command log parsing (`::command::`), file-command parsing
//! (`VH_ENV`, `VH_OUTPUT`, `VH_PATH`), and matrix template interpolation.

use std::collections::BTreeMap;

use indexmap::IndexMap;

/// Side-effects emitted explicitly by a task or step via command logging or files.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CommandEffects {
    pub env: IndexMap<String, String>,
    pub outputs: BTreeMap<String, String>,
    pub state: IndexMap<String, String>,
    pub paths: Vec<String>,
    pub masks: Vec<String>,
}

impl CommandEffects {
    /// Returns `true` if no effects were recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.env.is_empty()
            && self.outputs.is_empty()
            && self.state.is_empty()
            && self.paths.is_empty()
            && self.masks.is_empty()
    }

    /// Merges `other` into `self` in emission order.
    pub fn merge(&mut self, other: Self) {
        for (k, v) in other.env {
            self.env.insert(k, v);
        }
        for (k, v) in other.outputs {
            self.outputs.insert(k, v);
        }
        for (k, v) in other.state {
            self.state.insert(k, v);
        }
        self.paths.extend(other.paths);
        self.masks.extend(other.masks);
    }
}

/// A parsed CI/CD workflow command emitted on stdout (`::command::value`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorkflowCommand {
    AddMask(String),
    AddPath(String),
    SetOutput { name: String, value: String },
    SetEnv { name: String, value: String },
    SetState { name: String, value: String },
}

/// Parses one line of stdout for a `::command::` workflow instruction.
#[must_use]
pub fn parse_workflow_command(line: &str) -> Option<WorkflowCommand> {
    let stripped = line.trim_end_matches(['\r', '\n']);
    let rest = stripped.strip_prefix("::")?;
    let (header, raw_value) = rest.split_once("::")?;
    let header = header.trim();
    if header.is_empty() {
        return None;
    }

    let (cmd_name, params_str) = match header.find(char::is_whitespace) {
        Some(idx) => (&header[..idx], header[idx..].trim()),
        None => (header, ""),
    };
    let mut params = BTreeMap::new();
    if !params_str.is_empty() {
        for pair in params_str.split(',') {
            if let Some((k, v)) = pair.trim().split_once('=') {
                params.insert(
                    k.trim().to_ascii_lowercase(),
                    unescape_percent(v.trim(), true),
                );
            }
        }
    }

    let value = unescape_percent(raw_value, false);
    match cmd_name.to_ascii_lowercase().as_str() {
        "add-mask" => (!value.is_empty()).then_some(WorkflowCommand::AddMask(value)),
        "add-path" => {
            let trimmed = value.trim().to_owned();
            (!trimmed.is_empty()).then_some(WorkflowCommand::AddPath(trimmed))
        }
        "set-output" => {
            params
                .get("name")
                .filter(|n| !n.is_empty())
                .map(|name| WorkflowCommand::SetOutput {
                    name: name.clone(),
                    value,
                })
        }
        "set-env" | "export-env" => {
            params
                .get("name")
                .filter(|n| !n.is_empty())
                .map(|name| WorkflowCommand::SetEnv {
                    name: name.clone(),
                    value,
                })
        }
        "set-state" => {
            params
                .get("name")
                .filter(|n| !n.is_empty())
                .map(|name| WorkflowCommand::SetState {
                    name: name.clone(),
                    value,
                })
        }
        _ => None,
    }
}

fn unescape_percent(input: &str, property: bool) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let code = &input[i + 1..i + 3];
            let decoded = match code.to_ascii_uppercase().as_str() {
                "25" => Some('%'),
                "0D" => Some('\r'),
                "0A" => Some('\n'),
                "3A" if property => Some(':'),
                "2C" if property => Some(','),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                i += 3;
                continue;
            }
        }
        let rest = &input[i..];
        let Some(ch) = rest.chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Parses `VH_ENV` / `VH_OUTPUT` files supporting both `KEY=VALUE` and heredoc `KEY<<EOF` syntax.
#[must_use]
pub fn parse_env_file_contents(text: &str) -> IndexMap<String, String> {
    let mut map = IndexMap::new();
    let mut lines = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));

    while let Some(line) = lines.next() {
        if line.trim().is_empty() {
            continue;
        }
        if let Some((key_raw, delim_raw)) = line.split_once("<<") {
            let key = key_raw.trim();
            let delim = delim_raw.trim();
            if !key.is_empty() && !delim.is_empty() && !key.contains('=') {
                let mut body = Vec::new();
                for next_line in &mut lines {
                    if next_line == delim {
                        break;
                    }
                    body.push(next_line);
                }
                map.insert(key.to_owned(), body.join("\n"));
                continue;
            }
        }
        if let Some((key_raw, val)) = line.split_once('=') {
            let key = key_raw.trim();
            if !key.is_empty() {
                map.insert(key.to_owned(), val.to_owned());
            }
        }
    }
    map
}

/// Parses `VH_PATH` files containing one directory entry per line.
#[must_use]
pub fn parse_path_file_contents(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Substitutes `${{ matrix.<key> }}` and `${matrix.<key>}` expressions in strings.
#[must_use]
pub fn interpolate_matrix(input: &str, matrix: &BTreeMap<String, String>) -> String {
    if matrix.is_empty() || !input.contains("matrix.") {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after_dollar_brace = &rest[start + 2..];
        if let Some(after_double) = after_dollar_brace.strip_prefix('{') {
            if let Some(end) = after_double.find("}}") {
                let expr = after_double[..end].trim();
                if let Some(key) = expr.strip_prefix("matrix.")
                    && let Some(val) = matrix.get(key.trim())
                {
                    out.push_str(val);
                    rest = &after_double[end + 2..];
                    continue;
                }
            }
        } else if let Some(end) = after_dollar_brace.find('}') {
            let expr = after_dollar_brace[..end].trim();
            if let Some(key) = expr.strip_prefix("matrix.")
                && let Some(val) = matrix.get(key.trim())
            {
                out.push_str(val);
                rest = &after_dollar_brace[end + 1..];
                continue;
            }
        }
        out.push_str("${");
        rest = after_dollar_brace;
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_workflow_commands_and_percent_escaping() {
        assert_eq!(
            parse_workflow_command("::add-mask::s3cr3t%25\r\n"),
            Some(WorkflowCommand::AddMask("s3cr3t%".to_owned()))
        );
        assert_eq!(
            parse_workflow_command("::add-path::/opt/bin\n"),
            Some(WorkflowCommand::AddPath("/opt/bin".to_owned()))
        );
        assert_eq!(
            parse_workflow_command("::set-output name=ver::1.2%0A3"),
            Some(WorkflowCommand::SetOutput {
                name: "ver".to_owned(),
                value: "1.2\n3".to_owned(),
            })
        );
        assert_eq!(
            parse_workflow_command("::set-env name=TOKEN::abc%0D%0Adef"),
            Some(WorkflowCommand::SetEnv {
                name: "TOKEN".to_owned(),
                value: "abc\r\ndef".to_owned(),
            })
        );
        assert_eq!(
            parse_workflow_command("::export-env name=MODE::prod"),
            Some(WorkflowCommand::SetEnv {
                name: "MODE".to_owned(),
                value: "prod".to_owned(),
            })
        );
        assert_eq!(
            parse_workflow_command("::set-state name=version::2.1.0"),
            Some(WorkflowCommand::SetState {
                name: "version".to_owned(),
                value: "2.1.0".to_owned(),
            })
        );
        assert_eq!(parse_workflow_command("normal log line"), None);
    }

    #[test]
    fn parses_env_heredoc_and_path_files() {
        let env_raw = "FOO=bar\n\nMULTI<<EOF\nline1\nline2=x\nEOF\nBAZ=a=b\r\n";
        let env = parse_env_file_contents(env_raw);
        assert_eq!(env.get("FOO").map(String::as_str), Some("bar"));
        assert_eq!(env.get("MULTI").map(String::as_str), Some("line1\nline2=x"));
        assert_eq!(env.get("BAZ").map(String::as_str), Some("a=b"));

        let paths = parse_path_file_contents("  /usr/local/bin \n\n /opt/tools \n");
        assert_eq!(paths, vec!["/usr/local/bin", "/opt/tools"]);
    }

    #[test]
    fn interpolates_matrix_expressions() {
        let matrix = BTreeMap::from([
            ("os".to_owned(), "linux".to_owned()),
            ("arch".to_owned(), "amd64".to_owned()),
        ]);
        assert_eq!(
            interpolate_matrix("build-${{ matrix.os }}-${matrix.arch}", &matrix),
            "build-linux-amd64"
        );
        assert_eq!(
            interpolate_matrix("plain ${{ other.val }}", &matrix),
            "plain ${{ other.val }}"
        );
    }
}
