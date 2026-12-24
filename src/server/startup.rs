//! History-friendly planning for pane startup commands.
//!
//! Pure decision logic shared by pane restore and manual restart. PowerShell receives the
//! startup command through `-EncodedCommand` (base64 of a UTF-16LE script) with `-NoExit`, so the
//! command runs after profiles load and never enters the interactive command history. zsh and
//! fish receive the command with one leading space so the history skips it (zsh also gets
//! `-o HIST_IGNORE_SPACE`). Other shells keep the plain delayed input injection.

/// Shell arguments and optional delayed input injection for a pane startup command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellStartupPlan {
    pub args: Vec<String>,
    pub injected_command: Option<String>,
}

/// Shell families with distinct startup command strategies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellKind {
    PowerShell,
    Zsh,
    Fish,
    Fallback,
}

const PATH_SEPARATORS: [char; 2] = ['/', '\\'];
const WINDOWS_EXECUTABLE_SUFFIX: &str = ".exe";
const POWERSHELL_NO_EXIT_ARG: &str = "-NoExit";
const POWERSHELL_ENCODED_COMMAND_ARG: &str = "-EncodedCommand";
const POWERSHELL_SLEEP_CALL: &str = "[System.Threading.Thread]::Sleep";
const ZSH_OPTION_FLAG: &str = "-o";
const ZSH_HIST_IGNORE_SPACE: &str = "HIST_IGNORE_SPACE";
const HISTORY_IGNORE_SPACE_PREFIX: &str = " ";
const UTF16LE_BYTES_PER_UNIT: usize = 2;
const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const BASE64_PADDING: char = '=';
const BASE64_CHUNK_BYTES: usize = 3;
const BASE64_CHARS_PER_CHUNK: usize = 4;
const BASE64_CHAR_MASK: u32 = 0x3F;

/// Plans shell arguments and/or a delayed input line for a pane startup command.
///
/// A missing command or `skip` returns `base_args` unchanged without injection. PowerShell
/// embeds `delay_ms` in its script; other shells keep scheduling the delayed injection in the
/// server. The command text is never logged here.
pub fn plan_shell_startup(
    program: &str,
    base_args: &[String],
    command: Option<String>,
    delay_ms: u32,
    skip: bool,
) -> ShellStartupPlan {
    let command = if skip { None } else { command };
    let Some(command) = command else {
        return ShellStartupPlan {
            args: base_args.to_vec(),
            injected_command: None,
        };
    };

    match classify_shell(program) {
        ShellKind::PowerShell => {
            let script = power_shell_script(&command, delay_ms);
            let mut args = base_args.to_vec();
            args.push(POWERSHELL_NO_EXIT_ARG.to_string());
            args.push(POWERSHELL_ENCODED_COMMAND_ARG.to_string());
            args.push(encode_utf16le_base64(&script));
            ShellStartupPlan {
                args,
                injected_command: None,
            }
        }
        ShellKind::Zsh => {
            let mut args = base_args.to_vec();
            args.push(ZSH_OPTION_FLAG.to_string());
            args.push(ZSH_HIST_IGNORE_SPACE.to_string());
            ShellStartupPlan {
                args,
                injected_command: Some(history_ignored_input(&command)),
            }
        }
        ShellKind::Fish => ShellStartupPlan {
            args: base_args.to_vec(),
            injected_command: Some(history_ignored_input(&command)),
        },
        ShellKind::Fallback => ShellStartupPlan {
            args: base_args.to_vec(),
            injected_command: Some(command),
        },
    }
}

fn classify_shell(program: &str) -> ShellKind {
    let base_name = program.rsplit(PATH_SEPARATORS).next().unwrap_or(program);
    let lower = base_name.to_ascii_lowercase();
    let name = lower
        .strip_suffix(WINDOWS_EXECUTABLE_SUFFIX)
        .unwrap_or(&lower);

    match name {
        "pwsh" | "powershell" => ShellKind::PowerShell,
        "zsh" => ShellKind::Zsh,
        "fish" => ShellKind::Fish,
        _ => ShellKind::Fallback,
    }
}

fn power_shell_script(command: &str, delay_ms: u32) -> String {
    if delay_ms == 0 {
        return command.to_string();
    }

    format!("{POWERSHELL_SLEEP_CALL}({delay_ms}); {command}")
}

fn history_ignored_input(command: &str) -> String {
    format!("{HISTORY_IGNORE_SPACE_PREFIX}{command}")
}

fn encode_utf16le_base64(text: &str) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut bytes = Vec::with_capacity(units.len() * UTF16LE_BYTES_PER_UNIT);
    for unit in units {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }

    encode_base64(&bytes)
}

fn encode_base64(input: &[u8]) -> String {
    let mut output =
        String::with_capacity(input.len().div_ceil(BASE64_CHUNK_BYTES) * BASE64_CHARS_PER_CHUNK);
    for chunk in input.chunks(BASE64_CHUNK_BYTES) {
        let first = chunk.first().copied().map_or(0, u32::from);
        let second = chunk.get(1).copied().map_or(0, u32::from);
        let third = chunk.get(2).copied().map_or(0, u32::from);
        let packed = (first << 16) | (second << 8) | third;
        output.push(base64_char((packed >> 18) & BASE64_CHAR_MASK));
        output.push(base64_char((packed >> 12) & BASE64_CHAR_MASK));
        if chunk.len() > 1 {
            output.push(base64_char((packed >> 6) & BASE64_CHAR_MASK));
        } else {
            output.push(BASE64_PADDING);
        }
        if chunk.len() > 2 {
            output.push(base64_char(packed & BASE64_CHAR_MASK));
        } else {
            output.push(BASE64_PADDING);
        }
    }

    output
}

fn base64_char(index: u32) -> char {
    char::from(BASE64_ALPHABET[(index & BASE64_CHAR_MASK) as usize])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::STARTUP_COMMAND_DELAY_MAX_MS;

    const WINDOWS_COMMAND_LINE_LIMIT: usize = 32_767;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    fn decode_base64(input: &str) -> Vec<u8> {
        let mut output = Vec::new();
        let mut buffer: u32 = 0;
        let mut bits: u32 = 0;
        for byte in input.bytes() {
            if byte == b'=' {
                break;
            }
            let value = match byte {
                b'A'..=b'Z' => byte - b'A',
                b'a'..=b'z' => byte - b'a' + 26,
                b'0'..=b'9' => byte - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                other => panic!("unexpected base64 byte {other}"),
            };
            buffer = (buffer << 6) | u32::from(value);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                output.push(((buffer >> bits) & 0xFF) as u8);
            }
        }
        output
    }

    fn decode_utf16le_base64(encoded: &str) -> String {
        let bytes = decode_base64(encoded);
        let (pairs, remainder) = bytes.as_chunks::<2>();
        assert!(remainder.is_empty(), "UTF-16LE bytes must be even");
        let units: Vec<u16> = pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
        String::from_utf16(&units).expect("valid UTF-16LE")
    }

    #[test]
    fn shell_classification_handles_paths_case_and_exe_suffixes() {
        let powershell_cases = [
            "pwsh",
            "PWSh",
            "pwsh.exe",
            "PWSH.EXE",
            "powershell",
            "PowerShell.EXE",
            r"C:\Program Files\PowerShell\7\pwsh.exe",
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
            "C:/Tools/pwsh.exe",
            "/usr/local/bin/pwsh",
        ];
        for program in powershell_cases {
            assert_eq!(
                classify_shell(program),
                ShellKind::PowerShell,
                "program {program:?}"
            );
        }

        for program in ["zsh", "/bin/zsh", "/opt/homebrew/bin/zsh", "ZSH", "zsh.exe"] {
            assert_eq!(
                classify_shell(program),
                ShellKind::Zsh,
                "program {program:?}"
            );
        }

        for program in ["fish", "/usr/bin/fish", r"C:\Tools\FISH.EXE"] {
            assert_eq!(
                classify_shell(program),
                ShellKind::Fish,
                "program {program:?}"
            );
        }

        for program in [
            "cmd",
            "cmd.exe",
            r"C:\Windows\System32\cmd.exe",
            "bash",
            "/bin/bash",
            "sh",
            "/bin/sh",
            "nu",
            "/usr/bin/zsh-custom",
            "",
            "pwsh/",
        ] {
            assert_eq!(
                classify_shell(program),
                ShellKind::Fallback,
                "program {program:?}"
            );
        }
    }

    #[test]
    fn missing_or_skipped_command_keeps_base_arguments_unchanged() {
        let base_args = strings(&["-NoLogo"]);
        for program in [
            "pwsh.exe",
            "/bin/zsh",
            "/usr/bin/fish",
            "cmd.exe",
            "/bin/sh",
            "custom-shell",
        ] {
            for delay_ms in [0, 1_500] {
                let no_command = plan_shell_startup(program, &base_args, None, delay_ms, false);
                assert_eq!(no_command.args, base_args);
                assert_eq!(no_command.injected_command, None);

                let skipped = plan_shell_startup(
                    program,
                    &base_args,
                    Some("echo skipped".to_string()),
                    delay_ms,
                    true,
                );
                assert_eq!(skipped.args, base_args);
                assert_eq!(skipped.injected_command, None);
            }
        }
    }

    #[test]
    fn powershell_plan_uses_no_exit_and_encoded_command_without_profile_flag() {
        let base_args = strings(&["-NoLogo"]);
        let command = "Write-Host \"a $x; b | c & d\" ; echo Привет";
        let plan = plan_shell_startup(
            r"C:\Program Files\PowerShell\7\pwsh.exe",
            &base_args,
            Some(command.to_string()),
            0,
            false,
        );

        assert_eq!(plan.injected_command, None);
        assert_eq!(plan.args.len(), base_args.len() + 3);
        assert_eq!(plan.args[0], "-NoLogo");
        assert_eq!(plan.args[1], "-NoExit");
        assert_eq!(plan.args[2], "-EncodedCommand");
        assert!(!plan.args.iter().any(|arg| arg == "-NoProfile"));
        assert_eq!(decode_utf16le_base64(&plan.args[3]), command);
    }

    #[test]
    fn powershell_plan_embeds_delay_sleep_and_matches_known_vector() {
        let plan = plan_shell_startup(
            "powershell.exe",
            &strings(&["-NoLogo"]),
            Some("echo hi".to_string()),
            1_500,
            false,
        );

        assert_eq!(plan.injected_command, None);
        assert_eq!(
            plan.args,
            strings(&[
                "-NoLogo",
                "-NoExit",
                "-EncodedCommand",
                "WwBTAHkAcwB0AGUAbQAuAFQAaAByAGUAYQBkAGkAbgBnAC4AVABoAHIAZQBhAGQAXQA6ADoAUwBsAGUAZQBwACgAMQA1ADAAMAApADsAIABlAGMAaABvACAAaABpAA==",
            ])
        );
        assert_eq!(
            decode_utf16le_base64(&plan.args[3]),
            "[System.Threading.Thread]::Sleep(1500); echo hi"
        );

        let immediate = plan_shell_startup("pwsh", &[], Some("echo hi".to_string()), 0, false);
        assert_eq!(
            immediate.args,
            strings(&["-NoExit", "-EncodedCommand", "ZQBjAGgAbwAgAGgAaQA="])
        );
        assert_eq!(decode_utf16le_base64(&immediate.args[2]), "echo hi");
        assert_eq!(immediate.injected_command, None);

        let max_delay = plan_shell_startup(
            "pwsh.exe",
            &[],
            Some("echo hi".to_string()),
            STARTUP_COMMAND_DELAY_MAX_MS,
            false,
        );
        assert_eq!(
            decode_utf16le_base64(&max_delay.args[2]),
            "[System.Threading.Thread]::Sleep(60000); echo hi"
        );
    }

    #[test]
    fn utf16le_base64_vectors_cover_padding_cyrillic_and_surrogate_pairs() {
        let vectors = [
            ("a", "YQA="),
            ("ab", "YQBiAA=="),
            ("abc", "YQBiAGMA"),
            ("echo hi", "ZQBjAGgAbwAgAGgAaQA="),
            ("Привет", "HwRABDgEMgQ1BEIE"),
            ("😀", "PdgA3g=="),
        ];
        for (text, expected) in vectors {
            assert_eq!(encode_utf16le_base64(text), expected, "text {text:?}");
            assert_eq!(decode_utf16le_base64(expected), text);
        }
        assert_eq!(encode_utf16le_base64(""), "");

        let emoji_plan = plan_shell_startup("pwsh.exe", &[], Some("😀".to_string()), 0, false);
        assert_eq!(emoji_plan.args[2], "PdgA3g==");
        assert_eq!(decode_utf16le_base64(&emoji_plan.args[2]), "😀");
    }

    #[test]
    fn powershell_encoded_command_stays_within_command_line_limit() {
        let command = "я".repeat(crate::model::STARTUP_COMMAND_MAX_BYTES / 2);
        let base_args = strings(&["-NoLogo"]);
        let plan = plan_shell_startup(
            "pwsh.exe",
            &base_args,
            Some(command.clone()),
            STARTUP_COMMAND_DELAY_MAX_MS,
            false,
        );

        let total_len: usize = "pwsh.exe".len() + plan.args.iter().map(String::len).sum::<usize>();
        assert!(total_len < WINDOWS_COMMAND_LINE_LIMIT);
        assert_eq!(
            decode_utf16le_base64(&plan.args[3]),
            format!("[System.Threading.Thread]::Sleep(60000); {command}")
        );
    }

    #[test]
    fn zsh_plan_enables_hist_ignore_space_and_prefixes_injection() {
        let plan = plan_shell_startup(
            "/bin/zsh",
            &[],
            Some("cargo test --lib".to_string()),
            0,
            false,
        );
        assert_eq!(plan.args, strings(&["-o", "HIST_IGNORE_SPACE"]));
        assert_eq!(plan.injected_command.as_deref(), Some(" cargo test --lib"));

        let delayed = plan_shell_startup(
            "ZSH.EXE",
            &strings(&["-d"]),
            Some("echo hi".to_string()),
            250,
            false,
        );
        assert_eq!(delayed.args, strings(&["-d", "-o", "HIST_IGNORE_SPACE"]));
        assert_eq!(delayed.injected_command.as_deref(), Some(" echo hi"));
    }

    #[test]
    fn fish_plan_prefixes_injection_without_extra_arguments() {
        let base_args = strings(&["--login"]);
        let plan = plan_shell_startup(
            "/usr/local/bin/fish",
            &base_args,
            Some("opencode".to_string()),
            250,
            false,
        );
        assert_eq!(plan.args, base_args);
        assert_eq!(plan.injected_command.as_deref(), Some(" opencode"));

        let no_base_args = plan_shell_startup("fish", &[], Some("echo hi".to_string()), 0, false);
        assert!(no_base_args.args.is_empty());
        assert_eq!(no_base_args.injected_command.as_deref(), Some(" echo hi"));
    }

    #[test]
    fn fallback_shells_keep_plain_injection_and_base_arguments() {
        let command = "echo hello && ls";
        for program in [
            "cmd",
            "cmd.exe",
            r"C:\Windows\System32\cmd.exe",
            "bash",
            "/bin/bash",
            "sh",
            "/bin/sh",
            r"C:\Tools\custom-shell.exe",
            "nu",
        ] {
            for delay_ms in [0, 750] {
                let base_args = strings(&["--flag"]);
                let plan = plan_shell_startup(
                    program,
                    &base_args,
                    Some(command.to_string()),
                    delay_ms,
                    false,
                );
                assert_eq!(plan.args, base_args, "program {program:?}");
                assert_eq!(
                    plan.injected_command.as_deref(),
                    Some(command),
                    "program {program:?}"
                );
            }

            let no_base = plan_shell_startup(program, &[], Some(command.to_string()), 0, false);
            assert!(no_base.args.is_empty(), "program {program:?}");
            assert_eq!(
                no_base.injected_command.as_deref(),
                Some(command),
                "program {program:?}"
            );
        }
    }
}
