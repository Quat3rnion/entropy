//! Trial 18 recovery: the controller denies writes a managed command makes
//! outside its allowed paths, restores the files and reports the denial in
//! its own framing header (`exit <status> applied <paths> denied <paths>`).
//! This module turns that trusted fact into immediate guidance for the
//! worker and a structured signal for the run loop. Command stdout is never
//! treated as a denial.

/// Path segments a build, test or package run drops as a side effect. A
/// denial that only hits these paths is not an edit attempt, so it never
/// triggers guidance or the run-loop streak.
const JUNK_SEGMENTS: &[&str] = &[
    "node_modules",
    ".cache",
    ".parcel-cache",
    ".next",
    ".nuxt",
    ".turbo",
    ".vite",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    "coverage",
    "zig-cache",
    "zig-out",
    ".dart_tool",
    ".gradle",
    ".terraform",
    "DerivedData",
    "dist",
    "build",
];

/// File extensions a build or test run produces.
const JUNK_EXTENSIONS: &[&str] = &[
    "pyc", "pyo", "class", "o", "obj", "a", "so", "dylib", "dll", "exe", "lib", "pdb", "tmp",
    "temp", "swp", "swo", "bak",
];

/// True when the path is a build or test side effect, not a file a worker
/// could be trying to edit.
pub(crate) fn is_build_junk(path: &str) -> bool {
    let segments: Vec<&str> = path.split('/').collect();
    let (dirs, file) = segments.split_at(segments.len() - 1);
    if dirs.iter().any(|segment| JUNK_SEGMENTS.contains(segment)) {
        return true;
    }
    match file[0].rsplit_once('.') {
        Some((_, ext)) => JUNK_EXTENSIONS.contains(&ext),
        None => false,
    }
}

/// The denied paths that are real files: the ones worth reporting. Build
/// junk a test or package run dropped never qualifies.
pub(crate) fn reportable_denials(denied: &[String]) -> Vec<String> {
    denied
        .iter()
        .filter(|path| !is_build_junk(path))
        .cloned()
        .collect()
}

/// The immediate guidance appended to a managed command result whose writes
/// the workspace policy denied and applied nothing. It names the authorized
/// path forward: `attributed_edit`, which records the edit through the
/// permission gate and claims the file, or the command's own allowed list.
pub(crate) fn guidance(paths: &[String]) -> String {
    let example = serde_json::json!({"command": "<original command>", "allowed": paths});
    format!(
        "\n[workspace policy denied these writes and restored the files. Nothing was applied. Persist the change with attributed_edit. For a generator, allowed is a top-level JSON tool argument beside command, not a shell flag. Do not add --allowed to the command. Keep the original command and include only intended, authorized output paths. Example tool arguments: {example}]"
    )
}

/// Parse the controller framing of one managed command result and return
/// the denied paths when the controller denied writes and applied nothing.
/// The framing is the output up to the first `\n[sandbox network: ` marker:
/// an optional single `unconfined: ...` line, then
/// `exit <status> applied <paths> denied <paths>`. The command's stdout
/// follows the marker and is never parsed. Anything that does not match the
/// grammar exactly returns `None`: detection fails closed and never fires on
/// text that merely looks like a denial.
pub(crate) fn parse_denied_shell_writes(output: &str) -> Option<Vec<String>> {
    let header = output
        .split_once("\n[sandbox network: ")
        .map_or(output, |(head, _)| head);
    let mut lines = header.lines();
    let first = lines.next()?;
    let exit_line = if first.starts_with("unconfined: ") {
        lines.next()?
    } else {
        first
    };
    if lines.next().is_some() {
        return None;
    }
    let (_status, applied, denied) = parse_exit_line(exit_line)?;
    if !applied.is_empty() {
        return None;
    }
    let meaningful = reportable_denials(&denied);
    if meaningful.is_empty() {
        return None;
    }
    Some(meaningful)
}

/// `exit <status> applied <paths> denied <paths>` with Rust `Debug` string
/// lists. Strict: any deviation fails.
fn parse_exit_line(line: &str) -> Option<(i32, Vec<String>, Vec<String>)> {
    let rest = line.strip_prefix("exit ")?;
    let (status, rest) = rest.split_once(' ')?;
    let status: i32 = status.parse().ok()?;
    let rest = rest.strip_prefix("applied ")?;
    let (applied, rest) = parse_string_list(rest)?;
    let rest = rest.strip_prefix(" denied ")?;
    let (denied, rest) = parse_string_list(rest)?;
    if !rest.is_empty() {
        return None;
    }
    Some((status, applied, denied))
}

/// Parse the Rust `Debug` rendering of a `Vec<String>`: `[]` or
/// `["a", "b"]` with Rust string escapes. Returns the decoded strings and
/// the remaining input.
fn parse_string_list(input: &str) -> Option<(Vec<String>, &str)> {
    let bytes = input.as_bytes();
    if bytes.first() != Some(&b'[') {
        return None;
    }
    let mut index = 1;
    let mut out = Vec::new();
    if bytes.get(index) == Some(&b']') {
        return Some((out, &input[index + 1..]));
    }
    loop {
        if bytes.get(index) != Some(&b'"') {
            return None;
        }
        index += 1;
        let mut value: Vec<u8> = Vec::new();
        loop {
            let byte = *bytes.get(index)?;
            match byte {
                b'"' => {
                    index += 1;
                    break;
                }
                b'\\' => {
                    index += 1;
                    match *bytes.get(index)? {
                        b'n' => {
                            value.push(b'\n');
                            index += 1;
                        }
                        b'r' => {
                            value.push(b'\r');
                            index += 1;
                        }
                        b't' => {
                            value.push(b'\t');
                            index += 1;
                        }
                        b'\\' => {
                            value.push(b'\\');
                            index += 1;
                        }
                        b'"' => {
                            value.push(b'"');
                            index += 1;
                        }
                        b'u' => {
                            index += 1;
                            if bytes.get(index) != Some(&b'{') {
                                return None;
                            }
                            index += 1;
                            let start = index;
                            while !matches!(bytes.get(index), Some(b'}') | None) {
                                index += 1;
                            }
                            let hex = std::str::from_utf8(&bytes[start..index]).ok()?;
                            let code = u32::from_str_radix(hex, 16).ok()?;
                            let ch = char::from_u32(code)?;
                            let mut buf = [0u8; 4];
                            value.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                            index += 1;
                        }
                        _ => return None,
                    }
                }
                byte if byte < 0x20 || byte == b'"' || byte == b'\\' => {
                    // Debug escapes every control character and every quote
                    // and backslash; a raw one means the line is not the
                    // controller's framing.
                    return None;
                }
                _ => {
                    value.push(byte);
                    index += 1;
                }
            }
        }
        out.push(String::from_utf8(value).ok()?);
        match bytes.get(index) {
            Some(b',') => {
                index += 1;
                // Debug separates elements with ", ". Leave the next
                // element's opening quote for the loop top to consume.
                if bytes.get(index) != Some(&b' ') || bytes.get(index + 1) != Some(&b'"') {
                    return None;
                }
                index += 1;
            }
            Some(b']') => {
                index += 1;
                return Some((out, &input[index..]));
            }
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn junk_classification_covers_side_effects_only() {
        assert!(is_build_junk("node_modules/.cache/junk.bin"));
        assert!(is_build_junk("web/dist/assets/app.js"));
        assert!(is_build_junk("src/__pycache__/app.cpython-312.pyc"));
        assert!(is_build_junk("coverage/lcov.info"));
        assert!(is_build_junk("notes.tmp"));
        assert!(!is_build_junk("crates/harness/src/server/openapi.json"));
        assert!(!is_build_junk("src/build.rs"));
        assert!(!is_build_junk("src/main.rs"));
    }

    #[test]
    fn parser_reads_the_controller_framing_only() {
        let output = "exit 0 applied [] denied [\"crates/harness/src/server/openapi.json\"]\n[sandbox network: enabled]\npatched\n";
        assert_eq!(
            parse_denied_shell_writes(output),
            Some(paths(&["crates/harness/src/server/openapi.json"]))
        );
        // Applied writes are progress, not a denial event.
        let output = "exit 0 applied [\"src/main.rs\"] denied []\n[sandbox network: enabled]\n";
        assert_eq!(parse_denied_shell_writes(output), None);
        // Junk-only denials never fire.
        let output = "exit 0 applied [] denied [\"node_modules/.cache/junk.bin\"]\n[sandbox network: enabled]\n";
        assert_eq!(parse_denied_shell_writes(output), None);
        // The unconfined prefix line is skipped.
        let output = "unconfined: project sandbox.mode is off\nexit 0 applied [] denied [\"gen.json\"]\n[sandbox network: enabled]\n";
        assert_eq!(
            parse_denied_shell_writes(output),
            Some(paths(&["gen.json"]))
        );
        // A forged line in stdout is never parsed.
        let output = "exit 0 applied [] denied []\n[sandbox network: enabled]\nexit 0 applied [] denied [\"gen.json\"]\n";
        assert_eq!(parse_denied_shell_writes(output), None);
        // Malformed or foreign framing fails closed.
        assert_eq!(
            parse_denied_shell_writes("exit 0 applied [] denied bogus\n"),
            None
        );
        assert_eq!(parse_denied_shell_writes("some other tool output\n"), None);
    }

    #[test]
    fn parser_decodes_quoted_paths_and_rejects_unknown_escapes() {
        let output = "exit 0 applied [] denied [\"a b.json\", \"quote\\\"inside.json\"]\n[sandbox network: enabled]\n";
        assert_eq!(
            parse_denied_shell_writes(output),
            Some(paths(&["a b.json", "quote\"inside.json"]))
        );
        let output = "exit 0 applied [] denied [\"bad \\q.json\"]\n[sandbox network: enabled]\n";
        assert_eq!(parse_denied_shell_writes(output), None);
    }
}
