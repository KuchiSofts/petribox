//! Scans text for personal data that must never be committed.

use regex::Regex;
use std::fmt;
use std::io;
use std::path::Path;
use std::process::Command;
use std::sync::LazyLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    WindowsProfilePath,
    UnixHomePath,
    Email,
    ProductKey,
    DenyListed,
}

impl Rule {
    fn label(self) -> &'static str {
        match self {
            Rule::WindowsProfilePath => "windows-profile-path",
            Rule::UnixHomePath => "unix-home-path",
            Rule::Email => "email",
            Rule::ProductKey => "product-key",
            Rule::DenyListed => "deny-listed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub path: String,
    pub line: usize,
    pub rule: Rule,
}

/// Prints the place and the rule, never the matched text.
impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.path, self.line, self.rule.label())
    }
}

/// A line carrying this marker is skipped.
const ALLOW_MARKER: &str = "privacy-check: allow";
/// Account names that identify nobody.
const GENERIC_NAMES: [&str; 6] = ["tester", "user", "username", "name", "public", "default"];
/// Environment values too common to use as deny-list words.
const COMMON_ACCOUNTS: [&str; 5] = ["admin", "administrator", "owner", "runner", "root"];
const ALLOWED_EMAIL_DOMAINS: [&str; 2] = ["users.noreply.github.com", "example.com"];
const MIN_DENY_LEN: usize = 3;

static WINDOWS_PROFILE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b[a-z]:[\\/]+users[\\/]+([^\\/\s"'<>|:*?{}$%]+)"#).unwrap()
});
static UNIX_HOME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"/(?:home|Users)/([^\\/\s"'<>|:*?{}$%]+)"#).unwrap());
static EMAIL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z0-9._%+-]+@((?:[A-Za-z0-9-]+\.)+[A-Za-z]{2,})").unwrap());
static PRODUCT_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b[A-Z0-9]{5}(?:-[A-Z0-9]{5}){4}\b").unwrap());

fn is_generic(name: &str) -> bool {
    GENERIC_NAMES.iter().any(|g| g.eq_ignore_ascii_case(name))
}

/// Returns one finding per rule broken on each line of `text`.
pub fn scan_text(path: &str, text: &str, deny: &[String]) -> Vec<Finding> {
    let deny: Vec<String> = deny.iter().map(|d| d.to_lowercase()).collect();
    let mut findings = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.contains(ALLOW_MARKER) {
            continue;
        }
        let mut rules = Vec::new();
        if WINDOWS_PROFILE
            .captures_iter(line)
            .any(|c| !is_generic(&c[1]))
        {
            rules.push(Rule::WindowsProfilePath);
        } else if UNIX_HOME.captures_iter(line).any(|c| !is_generic(&c[1])) {
            rules.push(Rule::UnixHomePath);
        }
        let foreign_email = EMAIL.captures_iter(line).any(|c| {
            let domain = c[1].to_lowercase();
            !ALLOWED_EMAIL_DOMAINS.contains(&domain.as_str())
        });
        if foreign_email {
            rules.push(Rule::Email);
        }
        if PRODUCT_KEY.is_match(line) {
            rules.push(Rule::ProductKey);
        }
        let lower = line.to_lowercase();
        if deny.iter().any(|word| lower.contains(word)) {
            rules.push(Rule::DenyListed);
        }
        findings.extend(rules.into_iter().map(|rule| Finding {
            path: path.to_string(),
            line: index + 1,
            rule,
        }));
    }
    findings
}

/// Words that must not appear anywhere: this machine's account and host
/// names, plus the lines of an optional local deny-list file.
pub fn deny_list(env: &dyn Fn(&str) -> Option<String>, extra: Option<&str>) -> Vec<String> {
    let from_env = ["USERNAME", "COMPUTERNAME", "USERDOMAIN"]
        .into_iter()
        .filter_map(env)
        .filter(|value| {
            let value = value.trim();
            !is_generic(value)
                && !COMMON_ACCOUNTS
                    .iter()
                    .any(|c| c.eq_ignore_ascii_case(value))
        });
    let from_file = extra.unwrap_or_default().lines().map(str::to_string);
    let mut words: Vec<String> = Vec::new();
    for entry in from_env.chain(from_file) {
        let entry = entry.trim();
        let known = words.iter().any(|w| w.eq_ignore_ascii_case(entry));
        if entry.chars().count() >= MIN_DENY_LEN && !known {
            words.push(entry.to_string());
        }
    }
    words
}

fn git(root: &Path, args: &[&str]) -> io::Result<Vec<u8>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(io::Error::other(message));
    }
    Ok(output.stdout)
}

/// Scans every tracked file, or with `staged` the content about to be committed.
pub fn scan_repo(root: &Path, staged: bool) -> io::Result<Vec<Finding>> {
    let local_list = std::fs::read_to_string(root.join(".privacy-denylist")).ok();
    let deny = deny_list(&|key| std::env::var(key).ok(), local_list.as_deref());
    let listing = if staged {
        git(
            root,
            &["diff", "--cached", "--name-only", "--diff-filter=ACM", "-z"],
        )?
    } else {
        git(root, &["ls-files", "-z"])?
    };
    let mut findings = Vec::new();
    for raw in listing.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        let path = String::from_utf8_lossy(raw).into_owned();
        let content = if staged {
            git(root, &["show", &format!(":{path}")])?
        } else {
            match std::fs::read(root.join(&path)) {
                Ok(bytes) => bytes,
                Err(_) => continue, // tracked but deleted in the working tree
            }
        };
        if content.contains(&0) {
            continue; // binary
        }
        findings.extend(scan_text(&path, &String::from_utf8_lossy(&content), &deny));
    }
    Ok(findings)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Inputs are built from parts so this file passes its own check.

    fn rules(text: &str) -> Vec<Rule> {
        scan_text("f", text, &["WORKSTATION7".into()])
            .into_iter()
            .map(|f| f.rule)
            .collect()
    }

    #[test]
    fn finds_profile_paths() {
        let bs = '\\';
        assert_eq!(
            rules(&format!("C:{bs}Users{bs}alice{bs}x")),
            [Rule::WindowsProfilePath]
        );
        assert_eq!(
            rules(&format!("c:/users/{}/x", "alice")),
            [Rule::WindowsProfilePath]
        );
        assert_eq!(rules(&format!("/{}/alice/x", "home")), [Rule::UnixHomePath]);
        assert_eq!(
            rules(&format!("/{}/alice/x", "Users")),
            [Rule::UnixHomePath]
        );
    }

    #[test]
    fn allows_generic_names() {
        for name in ["tester", "user", "username", "name", "public", "default"] {
            let text = format!("/{}/{name}/x C:{}Users{}{name}", "home", '\\', '\\');
            assert!(rules(&text).is_empty(), "{name}");
        }
    }

    #[test]
    fn finds_emails_outside_allowlist() {
        assert_eq!(rules(&format!("alice{}mail.test", '@')), [Rule::Email]);
        let allowed = format!("1+bob{}users.noreply.github.com a{}example.com", '@', '@');
        assert!(rules(&allowed).is_empty());
    }

    #[test]
    fn finds_product_keys() {
        let key = ["ABCDE", "12345", "FGHIJ", "67890", "KLMNO"].join("-");
        assert_eq!(rules(&key), [Rule::ProductKey]);
    }

    #[test]
    fn finds_deny_listed_words_in_any_case() {
        assert_eq!(rules("built on workstation7 today"), [Rule::DenyListed]);
    }

    #[test]
    fn allow_marker_skips_the_line() {
        let line = format!(
            "alice{}mail.test  {}",
            '@',
            ["privacy-check:", "allow"].join(" ")
        );
        assert!(rules(&line).is_empty());
    }

    #[test]
    fn reports_line_numbers() {
        let text = format!("ok\n/{}/alice", "home");
        assert_eq!(scan_text("f", &text, &[])[0].line, 2);
    }

    #[test]
    fn deny_list_from_env_and_file() {
        let env = |k: &str| match k {
            "USERNAME" => Some("Alice".to_string()),
            "COMPUTERNAME" => Some("PC".to_string()),
            _ => None,
        };
        // Entries under 3 characters are dropped.
        assert_eq!(
            deny_list(&env, Some("Real Name\n\n")),
            ["Alice", "Real Name"]
        );
    }

    #[test]
    fn generic_account_names_are_not_deny_listed() {
        // An account called "User" must not turn every "user" in the code into a finding.
        let env = |k: &str| match k {
            "USERNAME" => Some("User".to_string()),
            "COMPUTERNAME" => Some("Admin".to_string()),
            _ => None,
        };
        assert!(deny_list(&env, None).is_empty());
    }

    #[test]
    fn tracked_files_are_clean() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap();
        let findings = scan_repo(root, false).unwrap();
        let report: Vec<String> = findings.iter().map(|f| f.to_string()).collect();
        assert!(findings.is_empty(), "{}", report.join("\n"));
    }
}
