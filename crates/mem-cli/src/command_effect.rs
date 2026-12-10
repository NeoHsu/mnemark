use crate::args::{
    AmbiguityCommand, ArtifactCommand, BundleCommand, Command, GraphCommand, SetupCommand,
    WorkflowCommand,
};
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StoreAccess {
    None,
    ReadOnly,
    SharedLock,
    ExclusiveLock,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NetworkEffect {
    None,
    Fetch,
    Push,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct CommandEffect {
    pub(crate) store_access: StoreAccess,
    pub(crate) durable_write: bool,
    pub(crate) rebuildable_write: bool,
    pub(crate) output_file_write: bool,
    pub(crate) network: NetworkEffect,
}

impl CommandEffect {
    const fn new(store_access: StoreAccess) -> Self {
        Self {
            store_access,
            durable_write: false,
            rebuildable_write: false,
            output_file_write: false,
            network: NetworkEffect::None,
        }
    }

    const fn durable(mut self) -> Self {
        self.durable_write = true;
        self
    }

    const fn rebuildable(mut self) -> Self {
        self.rebuildable_write = true;
        self
    }

    const fn output_file(mut self) -> Self {
        self.output_file_write = true;
        self
    }

    const fn network(mut self, network: NetworkEffect) -> Self {
        self.network = network;
        self
    }

    pub(crate) const fn mutates(self) -> bool {
        self.durable_write
            || self.rebuildable_write
            || self.output_file_write
            || !matches!(self.network, NetworkEffect::None)
    }

    /// True when the command must not hold the store lock from start to end:
    /// it waits on a network peer, and takes the lock itself around each
    /// local step instead.
    pub(crate) const fn locks_in_steps(self) -> bool {
        !matches!(self.network, NetworkEffect::None)
    }

    pub(crate) fn classify(command: &Command) -> Self {
        let read_only = || Self::new(StoreAccess::ReadOnly);
        let exclusive = || Self::new(StoreAccess::ExclusiveLock);

        match command {
            Command::Init => exclusive().durable().rebuildable(),
            Command::Migrate(args) if args.dry_run => read_only(),
            Command::Migrate(_) => exclusive().durable().rebuildable(),
            Command::Save(_) | Command::Update(_) | Command::Supersede(_) | Command::Delete(_) => {
                exclusive().durable().rebuildable()
            }
            Command::Query(args) if args.touch && !args.no_touch && args.repair_index => {
                exclusive().durable().rebuildable()
            }
            Command::Query(args) if args.touch && !args.no_touch => exclusive().durable(),
            Command::Query(args) if args.repair_index => exclusive().rebuildable(),
            Command::Query(_) | Command::Show(_) => read_only(),
            // A focused prime and the graph reads build a stale graph
            // projection in memory, so they write nothing (ADR 0008).
            Command::Prime(_) | Command::Doctor(_) => read_only(),
            Command::Sync(args) if args.dry_run => read_only(),
            Command::Sync(args) => {
                exclusive()
                    .durable()
                    .rebuildable()
                    .network(if args.push && !args.no_push {
                        NetworkEffect::Push
                    } else {
                        NetworkEffect::Fetch
                    })
            }
            Command::Reindex => exclusive().rebuildable(),
            Command::Context(_) | Command::Config { .. } => Self::new(StoreAccess::None),
            Command::Contract(_) | Command::Schema { .. } | Command::Operation { .. } => {
                Self::new(StoreAccess::None)
            }
            Command::Setup { command } => {
                let writes_files = match command {
                    SetupCommand::List => false,
                    SetupCommand::ClaudeCode(args)
                    | SetupCommand::Codex(args)
                    | SetupCommand::Pi(args)
                    | SetupCommand::Antigravity(args)
                    | SetupCommand::Opencode(args) => !args.dry_run,
                };
                if writes_files {
                    Self::new(StoreAccess::None).output_file()
                } else {
                    Self::new(StoreAccess::None)
                }
            }
            Command::History(_) | Command::Stats(_) => read_only(),
            Command::Audit(args) if args.fix => exclusive().durable().rebuildable(),
            Command::Audit(_) | Command::Reconcile(_) | Command::Export(_) => read_only(),
            Command::Gc(_) | Command::Import(_) | Command::Merge(_) => {
                exclusive().durable().rebuildable()
            }
            Command::Bundle { command } => match command {
                BundleCommand::Inspect(_) => Self::new(StoreAccess::None),
                BundleCommand::Export(_) => Self::new(StoreAccess::SharedLock).output_file(),
                BundleCommand::Import(_) => exclusive().durable().rebuildable(),
            },
            Command::Retro { .. } => read_only(),
            Command::Workflow { command } => match command {
                WorkflowCommand::Record(_) => exclusive().durable().rebuildable(),
                WorkflowCommand::New(_) => Self::new(StoreAccess::None).output_file(),
                WorkflowCommand::Validate(args) if args.file.is_some() && !args.check_artifacts => {
                    Self::new(StoreAccess::None)
                }
                WorkflowCommand::List(_)
                | WorkflowCommand::Show(_)
                | WorkflowCommand::Find(_)
                | WorkflowCommand::Validate(_) => read_only(),
            },
            Command::Artifact { command } => match command {
                ArtifactCommand::Add(_)
                | ArtifactCommand::Update(_)
                | ArtifactCommand::Remove(_) => exclusive().durable().rebuildable(),
                ArtifactCommand::List | ArtifactCommand::Check | ArtifactCommand::Show(_) => {
                    read_only()
                }
            },
            Command::Ambiguity { command } => match command {
                AmbiguityCommand::List(_) => read_only(),
                AmbiguityCommand::Add(_) | AmbiguityCommand::Resolve(_) => {
                    exclusive().durable().rebuildable()
                }
            },
            Command::Graph { command } => match command {
                GraphCommand::Stats
                | GraphCommand::Review(_)
                | GraphCommand::Explain(_)
                | GraphCommand::Path(_)
                | GraphCommand::Query(_)
                | GraphCommand::Export(_)
                | GraphCommand::Candidates(_) => read_only(),
                GraphCommand::Ingest(_) | GraphCommand::Accept(_) | GraphCommand::Reject(_) => {
                    exclusive().durable().rebuildable()
                }
                GraphCommand::Rebuild => exclusive().rebuildable(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::Cli;
    use clap::Parser;

    fn effect(args: &[&str]) -> CommandEffect {
        let cli = Cli::try_parse_from(args)
            .unwrap_or_else(|error| panic!("parse {}: {error}", args.join(" ")));
        CommandEffect::classify(&cli.command)
    }

    #[test]
    fn classifies_conditional_and_network_effects() {
        let none = CommandEffect::new(StoreAccess::None);
        let read = CommandEffect::new(StoreAccess::ReadOnly);
        let exclusive = CommandEffect::new(StoreAccess::ExclusiveLock);

        let cases: &[(&[&str], CommandEffect)] = &[
            (&["mem", "contract"], none),
            (&["mem", "schema", "list"], none),
            (&["mem", "operation", "list"], none),
            (&["mem", "context", "--detect"], none),
            (&["mem", "config", "show"], none),
            (&["mem", "setup", "list"], none),
            (&["mem", "setup", "pi", "--dry-run"], none),
            (&["mem", "setup", "pi"], none.output_file()),
            (&["mem", "migrate", "--dry-run"], read),
            (&["mem", "query", "term"], read),
            (&["mem", "show", "name", "id:other"], read),
            (&["mem", "query", "term", "--touch"], exclusive.durable()),
            (
                &["mem", "query", "term", "--repair-index"],
                exclusive.rebuildable(),
            ),
            (
                &["mem", "query", "term", "--touch", "--repair-index"],
                exclusive.durable().rebuildable(),
            ),
            (&["mem", "prime", "--focus", "task"], read),
            (&["mem", "sync", "--dry-run"], read),
            (
                &["mem", "sync"],
                exclusive
                    .durable()
                    .rebuildable()
                    .network(NetworkEffect::Fetch),
            ),
            (
                &["mem", "sync", "--push"],
                exclusive
                    .durable()
                    .rebuildable()
                    .network(NetworkEffect::Push),
            ),
            (
                &["mem", "bundle", "export", "store.tgz"],
                CommandEffect::new(StoreAccess::SharedLock).output_file(),
            ),
            (&["mem", "bundle", "inspect", "store.tgz"], none),
            (
                &["mem", "workflow", "show", "release", "--with-graph-context"],
                read,
            ),
            (&["mem", "workflow", "new", "release"], none.output_file()),
            (
                &["mem", "workflow", "validate", "--file", "release.yaml"],
                none,
            ),
            (
                &[
                    "mem",
                    "workflow",
                    "validate",
                    "--file",
                    "release.yaml",
                    "--check-artifacts",
                ],
                read,
            ),
            (&["mem", "artifact", "list"], read),
            (
                &["mem", "artifact", "remove", "helper"],
                exclusive.durable().rebuildable(),
            ),
            (&["mem", "ambiguity", "list"], read),
            (&["mem", "graph", "stats"], read),
            (&["mem", "graph", "review"], read),
            (&["mem", "graph", "candidates"], read),
            (&["mem", "graph", "candidates", "--unlinked"], read),
            (&["mem", "graph", "query", "release"], read),
            (&["mem", "graph", "explain", "release"], read),
            (&["mem", "graph", "path", "release", "deploy"], read),
            (&["mem", "graph", "export"], read),
            (&["mem", "graph", "rebuild"], exclusive.rebuildable()),
            (
                &["mem", "graph", "ingest", "edges.json"],
                exclusive.durable().rebuildable(),
            ),
        ];

        for (args, expected) in cases {
            assert_eq!(effect(args), *expected, "{}", args.join(" "));
        }

        // Only a command that reaches the network releases the lock while it
        // runs; every other writer holds it from start to end.
        assert!(effect(&["mem", "sync"]).locks_in_steps());
        assert!(effect(&["mem", "sync", "--push"]).locks_in_steps());
        assert!(!effect(&["mem", "sync", "--dry-run"]).locks_in_steps());
        assert!(!effect(&["mem", "save", "--name", "x", "--content", "y"]).locks_in_steps());
        assert!(!effect(&["mem", "bundle", "export", "store.tgz"]).locks_in_steps());

        assert!(!effect(&["mem", "query", "anything"]).mutates());
        assert!(effect(&["mem", "save", "--name", "x", "--content", "y"]).mutates());
        assert!(!effect(&["mem", "setup", "pi", "--dry-run"]).mutates());
        assert!(effect(&["mem", "setup", "pi"]).mutates());
    }

    #[test]
    fn every_top_level_command_family_has_an_effect_case() {
        let cases: &[&[&str]] = &[
            &["mem", "init"],
            &["mem", "migrate"],
            &["mem", "save", "--name", "x", "--content", "x"],
            &["mem", "query"],
            &["mem", "show", "x"],
            &["mem", "prime"],
            &["mem", "doctor"],
            &["mem", "sync"],
            &["mem", "update", "x", "--content", "x"],
            &["mem", "supersede", "old", "new", "--content", "x"],
            &["mem", "delete", "x"],
            &["mem", "reindex"],
            &["mem", "context", "--detect"],
            &["mem", "config", "show"],
            &["mem", "contract"],
            &["mem", "schema", "list"],
            &["mem", "operation", "list"],
            &["mem", "setup", "list"],
            &["mem", "history"],
            &["mem", "stats"],
            &["mem", "audit"],
            &["mem", "reconcile"],
            &["mem", "gc"],
            &["mem", "export"],
            &["mem", "import", "memories.json"],
            &["mem", "merge", "theirs.db"],
            &["mem", "bundle", "inspect", "store.tgz"],
            &["mem", "retro", "daily"],
            &["mem", "workflow", "list"],
            &["mem", "artifact", "list"],
            &["mem", "ambiguity", "list"],
            &["mem", "graph", "stats"],
        ];

        for args in cases {
            let _ = effect(args);
        }
    }

    #[test]
    fn runtime_model_documents_conditional_effect_cases() {
        let runtime_model = include_str!("../../../docs/runtime-model.md");
        for required in [
            "`query --touch`",
            "`query --repair-index`",
            "`prime --focus`",
            "`sync --dry-run`",
            "`sync --push`",
            "`graph candidates --unlinked`",
            "`workflow show --with-graph-context`",
            "`workflow validate --file`",
        ] {
            assert!(
                runtime_model.contains(required),
                "runtime effect matrix must document {required}"
            );
        }
    }
}
