//! Commands that validate work by running it (ADR 0058, the investigation
//! contract): test suites, builds, type checks, linters and dependency
//! installs. An investigation establishes facts by reading; in auto mode it
//! does not run these by itself, they ask the operator (an exact-command rule
//! still decides for its command). Switchyard's own test gate runs the tests
//! the implementer names, outside the agent.
//!
//! Like [`crate::release_action`], this is a broad text scan of every word of
//! the command line (nested `sh -c "…"`, `&&`, pipes included), not a shell
//! parser: a false positive only means one more question.

use crate::release::{subcommand, words};

/// Tools that run tests, builds, checks or installs whatever their arguments.
const ALWAYS: &[&str] = &[
    "pytest",
    "py.test",
    "tox",
    "nox",
    "vitest",
    "jest",
    "mocha",
    "ava",
    "playwright",
    "cypress",
    "tsc",
    "eslint",
    "rspec",
    "phpunit",
    "ctest",
    "bazel",
    "bazelisk",
    "buck",
    "buck2",
    "ninja",
    "cmake",
    "nextest",
    "cargo-nextest",
];

fn npm_script(name: &str) -> bool {
    ["test", "build", "lint", "check", "typecheck", "type-check", "e2e", "coverage", "verify", "ci"]
        .iter()
        .any(|p| name.starts_with(p))
}

/// What the command would validate, if it would: e.g. `cargo test`, `npm install`.
pub fn validation_action(command: &str) -> Option<String> {
    let (_, w) = words(command);
    for i in 0..w.len() {
        let tool = w[i].as_str();
        let sub = |takes: &[&str]| subcommand(&w, i, takes).map(|(_, s)| s.to_owned());
        let hit = match tool {
            t if ALWAYS.contains(&t) => Some(t.to_owned()),
            "cargo" => {
                match sub(&["--manifest-path", "-p", "--package", "-Z", "--config", "-C"]).as_deref() {
                    Some(
                        s @ ("test" | "t" | "build" | "b" | "check" | "c" | "clippy" | "bench" | "nextest"
                        | "run" | "r" | "install" | "doc" | "miri"),
                    ) => Some(format!("cargo {s}")),
                    _ => None,
                }
            }
            "npm" | "pnpm" | "yarn" | "bun" => {
                match subcommand(&w, i, &["--prefix", "-C", "--cwd", "--filter", "-w", "--workspace"]) {
                    Some((
                        _,
                        s @ ("install" | "i" | "ci" | "add" | "test" | "t" | "tst" | "exec" | "dlx" | "x"),
                    )) => Some(format!("{tool} {s}")),
                    Some((j, "run" | "run-script")) => subcommand(&w, j, &[])
                        .filter(|(_, s)| npm_script(s))
                        .map(|(_, s)| format!("{tool} run {s}")),
                    // `yarn test`, `pnpm build`: scripts run without `run`.
                    Some((_, s)) if tool != "npm" && npm_script(s) => Some(format!("{tool} {s}")),
                    // A bare `yarn` installs.
                    None if tool == "yarn" => Some("yarn install".to_owned()),
                    _ => None,
                }
            }
            "npx" | "pnpx" | "bunx" => {
                Some(format!("{tool} {}", sub(&[]).unwrap_or_default()).trim().to_owned())
            }
            "go" => match sub(&[]).as_deref() {
                Some(s @ ("test" | "build" | "vet" | "install" | "run" | "generate")) => {
                    Some(format!("go {s}"))
                }
                _ => None,
            },
            "make" | "gmake" | "just" | "task" | "rake" => Some(match sub(&["-c", "-f", "-C"]) {
                Some(s) => format!("{tool} {s}"),
                None => tool.to_owned(),
            }),
            "mvn" | "mvnw" | "gradle" | "gradlew" | "sbt" | "lein" => Some(tool.to_owned()),
            "dotnet" | "swift" => match sub(&[]).as_deref() {
                Some(s @ ("test" | "build" | "run" | "restore")) => Some(format!("{tool} {s}")),
                _ => None,
            },
            "pip" | "pip3" | "uv" | "poetry" | "pipenv" | "bundle" | "gem" | "composer" => {
                match sub(&["-r", "--requirement", "-p", "--project", "--directory"]).as_deref() {
                    Some(s @ ("install" | "sync" | "add" | "update" | "lock" | "run" | "exec")) => {
                        Some(format!("{tool} {s}"))
                    }
                    Some("pip") => Some(format!("{tool} pip")),
                    None if tool == "bundle" => Some("bundle install".to_owned()),
                    _ => None,
                }
            }
            "python" | "python3" | "py" => {
                let m = w[i + 1..].iter().position(|t| t == "-m").map(|p| i + 1 + p);
                m.and_then(|j| w.get(j + 1))
                    .filter(|module| {
                        ["pytest", "unittest", "pip", "tox", "nox", "mypy", "build"]
                            .contains(&module.as_str())
                    })
                    .map(|module| format!("{tool} -m {module}"))
            }
            "node" => w[i + 1..].iter().find(|t| *t == "--test").map(|_| "node --test".to_owned()),
            "deno" => match sub(&[]).as_deref() {
                Some(s @ ("test" | "check" | "install" | "compile")) => Some(format!("deno {s}")),
                _ => None,
            },
            _ => None,
        };
        if hit.is_some() {
            return hit;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_check_and_install_commands_are_validation() {
        for (cmd, what) in [
            ("cargo test -p switchyard-core", "cargo test"),
            ("cargo build --workspace", "cargo build"),
            ("cargo clippy --all-targets -- -D warnings", "cargo clippy"),
            ("npm install", "npm install"),
            ("npm ci", "npm ci"),
            ("npm test", "npm test"),
            ("npm run build", "npm run build"),
            ("pnpm typecheck", "pnpm typecheck"),
            ("npx vitest run", "npx vitest"),
            ("/bin/zsh -lc 'cd apps && npx tsc --noEmit'", "npx tsc"),
            ("pytest -q tests", "pytest"),
            ("python3 -m pytest", "python3 -m pytest"),
            ("go test ./...", "go test"),
            ("make", "make"),
            ("pip install -r requirements.txt", "pip install"),
            ("CARGO_TARGET_DIR=/t cargo test", "cargo test"),
        ] {
            assert_eq!(validation_action(cmd).as_deref(), Some(what), "{cmd}");
        }
    }

    #[test]
    fn reading_and_searching_are_not_validation() {
        for cmd in [
            "ls -la",
            "rg -n validation src",
            "grep -rn cargo docs",
            "cat Cargo.toml",
            "git log --oneline -5",
            "git diff",
            "sed -n 1,40p src/lib.rs",
            "npm view react version",
            "cargo metadata --format-version 1",
            "cargo tree",
            "python3 -c 'print(1)'",
            "find . -name '*.rs'",
            "wc -l src/main.rs",
        ] {
            assert_eq!(validation_action(cmd), None, "{cmd}");
        }
    }
}
