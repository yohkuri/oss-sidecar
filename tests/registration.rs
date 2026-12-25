//! The commands and snippets that `setup` registers, as whole strings in
//! tests/registration.json. A registered command that changes looks stale to
//! `doctor`, and Codex asks its user to trust the hook again, so a change here
//! has to be meant.

mod support;

use oss_sidecar::agents::Agent;
use oss_sidecar::cli::setup;
use oss_sidecar::prelude;

fn agent_named(name: &str) -> Agent {
    Agent::ALL
        .into_iter()
        .find(|agent| agent.name() == name)
        .unwrap_or_else(|| panic!("no agent {name}"))
}

#[test]
fn what_is_registered_stays_as_it_was() {
    for (name, row) in support::registrations() {
        let arg = |i: usize| row["args"][i].as_str().expect("a string argument");
        // The executable as the snippet writes it, from the home of the case.
        let exe = |i| prelude::word(arg(i), row["home"].as_str().expect("a home"));
        let text = match row["operation"].as_str().expect("an operation") {
            "prelude.agent" => prelude::agent(agent_named(arg(0)), arg(1), &exe(2)),
            "setup" => setup::snippet(agent_named(arg(0)), &exe(1)) + "\n",
            "git_guard" => prelude::git_guard(arg(0), &exe(1)),
            "setup_git" => setup::git_config(&exe(0)) + "\n",
            other => panic!("unknown operation {other}"),
        };
        assert_eq!(text, row["expected"], "{name}");
    }
}
