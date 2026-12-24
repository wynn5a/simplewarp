//! Synthetic conversations, generated in code so that the repository holds no large fixtures.
//!
//! Each case tells a scripted story, whose planted facts the probes ask about, padded with
//! generated file contents, logs and small edits. Generation is seeded from the case id, so every
//! call returns the same conversations.

use local_inference::convert::stored_result;
use warp_multi_agent_api as api;
use warp_multi_agent_api::message::{self, Message, tool_call};
use warp_multi_agent_api::request::input::tool_call_result::Result as InputResult;

use crate::case::{Case, Origin, Probe, ProbeKind};

pub fn cases() -> Vec<Case> {
    vec![
        coding_long_en(),
        coding_long_zh(),
        huge_diffs(),
        noisy_output(),
        long_single_turn(),
        corrections(),
        skill_session(),
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Language {
    English,
    Chinese,
}

/// SplitMix64: varied filler that is the same on every run.
pub(crate) struct Sequence(u64);

impl Sequence {
    fn seeded(text: &str) -> Self {
        // FNV-1a.
        Self(text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        }))
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^ (mixed >> 31)
    }

    pub(crate) fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit as u64) as usize
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

const NOUNS: &[&str] = &[
    "session", "cursor", "ledger", "packet", "schema", "bucket", "segment", "replica", "token",
    "frame", "route", "shard", "digest", "lease", "journal", "window", "channel", "manifest",
    "snapshot", "queue", "column", "header", "region", "tenant", "cache", "index",
];
const VERBS: &[&str] = &[
    "resolve",
    "flush",
    "merge",
    "encode",
    "validate",
    "reserve",
    "advance",
    "collect",
    "rotate",
    "restore",
    "split",
    "publish",
    "normalize",
    "evict",
    "attach",
    "compare",
    "schedule",
    "drain",
];
const TYPES: &[&str] = &[
    "u32",
    "u64",
    "usize",
    "&str",
    "String",
    "Vec<u8>",
    "Option<u64>",
    "Duration",
    "PathBuf",
];
const MODULES: &[&str] = &[
    "storage", "network", "planner", "render", "auth", "config", "metrics", "parser", "worker",
    "registry",
];
const ZH_NOTES: &[&str] = &[
    "先检查边界条件，再写入共享状态，避免并发时读到半成品",
    "这里保留旧字段是为了兼容已经落盘的数据",
    "超时之后不要立刻重试，交给上层统一调度",
    "调用方必须持有写锁，否则顺序无法保证",
    "空列表直接返回，下游不接受长度为零的批次",
    "把错误原样向上抛出，由入口处决定如何展示",
    "按时间倒序排列，最近更新的记录排在最前面",
    "缓存命中时跳过校验，数据在写入时已经验证过",
    "分片数量变化后需要重新计算路由表",
    "日志里不能出现用户输入的原文，只记录长度",
];
const EN_NOTES: &[&str] = &[
    "Callers hold the write lock, otherwise the order is not guaranteed.",
    "The old field stays so that rows already on disk still load.",
    "An empty batch is rejected downstream, so return before building one.",
    "Retrying is the scheduler's job; report the timeout and stop.",
    "Validated on write, so a cache hit skips the check.",
    "The newest record sorts first because readers stop at the first match.",
    "Changing the shard count invalidates every cached route.",
    "Never log the raw input here, only its length.",
];

fn camel(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// Rust source that depends only on the path, so that a second read shows the same file.
fn rust_source(path: &str, functions: usize, language: Language) -> String {
    let mut seq = Sequence::seeded(path);
    let owner = camel(seq.pick(NOUNS));
    let mut out = format!(
        "use std::collections::HashMap;\n\nuse crate::{}::{};\n\npub struct {owner}Store {{\n",
        seq.pick(MODULES),
        camel(seq.pick(NOUNS)),
    );
    for index in 0..4 {
        let (noun, kind) = (seq.pick(NOUNS), seq.pick(TYPES).replace('&', "&'static "));
        out.push_str(&format!("    {noun}_{index}: {kind},\n"));
    }
    out.push_str(&format!("}}\n\nimpl {owner}Store {{\n"));
    for index in 0..functions {
        let (verb, noun, other) = (seq.pick(VERBS), seq.pick(NOUNS), seq.pick(NOUNS));
        let kind = seq.pick(TYPES);
        let limit = seq.below(4096);
        let note = match language {
            Language::English => seq.pick(EN_NOTES),
            Language::Chinese => seq.pick(ZH_NOTES),
        };
        out.push_str(&match seq.below(4) {
            0 => format!(
                "    /// {note}\n    pub fn {verb}_{noun}_{index}(&mut self, {other}: {kind}) -> Result<usize, StoreError> {{\n        let pending = self.{noun}s.iter().filter(|entry| entry.weight > {limit}).count();\n        if pending == 0 {{\n            return Err(StoreError::Missing(\"{other}\"));\n        }}\n        self.{other}_total += pending;\n        Ok(pending)\n    }}\n\n"
            ),
            1 => format!(
                "    // {note}\n    fn {verb}_{noun}_{index}(&self, {other}: {kind}) -> Option<&{}> {{\n        let key = format!(\"{noun}:{{{other}:?}}\");\n        match self.lookup.get(&key) {{\n            Some(found) if found.age < {limit} => Some(found),\n            Some(_) | None => None,\n        }}\n    }}\n\n",
                camel(noun)
            ),
            2 => format!(
                "    /// {note}\n    pub async fn {verb}_{noun}_{index}(&self, {other}: {kind}) -> anyhow::Result<()> {{\n        for chunk in self.{noun}s.chunks({}) {{\n            self.client.send(\"{verb}\", chunk).await?;\n            log::debug!(\"{verb} {{}} {noun} entries\", chunk.len());\n        }}\n        Ok(())\n    }}\n\n",
                limit + 1
            ),
            _ => format!(
                "    pub fn {verb}_{noun}_{index}(mut self, {other}: {kind}) -> Self {{\n        // {note}\n        self.options.insert(\"{noun}.{other}\", Setting::from({other}));\n        self.revision = self.revision.wrapping_add({limit});\n        self\n    }}\n\n"
            ),
        });
    }
    out.push_str("}\n");
    out
}

fn source_path(seq: &mut Sequence) -> String {
    format!(
        "crates/{}/src/{}_{}.rs",
        seq.pick(MODULES),
        seq.pick(NOUNS),
        seq.pick(VERBS)
    )
}

pub(crate) fn build_log(seq: &mut Sequence, lines: usize, language: Language) -> String {
    let mut out = String::new();
    for _ in 0..lines {
        let (module, noun, verb) = (seq.pick(MODULES), seq.pick(NOUNS), seq.pick(VERBS));
        let number = seq.below(9000);
        out.push_str(&match (seq.below(5), language) {
            (0, _) => format!("   Compiling {module}-{noun} v0.{}.{}\n", number % 40, number % 9),
            (1, _) => format!(
                "warning: unused variable: `{noun}`\n  --> crates/{module}/src/{noun}_{verb}.rs:{}:{}\n",
                number % 700,
                number % 60
            ),
            (2, _) => format!("test {module}::{noun}::{verb}s_the_{noun} ... ok\n"),
            (3, Language::Chinese) => {
                format!("[信息] {module} 模块：{}（{number} 毫秒）\n", seq.pick(ZH_NOTES))
            }
            (3, Language::English) => format!(
                "[{number:>6}ms] INFO {module}: {verb} finished for {noun} {:08x}\n",
                seq.next() as u32
            ),
            _ => format!("DEBUG {module}::{noun} {verb} attempt={} queued={number}\n", number % 7),
        });
    }
    out
}

/// A conversation being written.
pub(crate) struct Session {
    id: &'static str,
    language: Language,
    pub(crate) seq: Sequence,
    messages: Vec<api::Message>,
    calls: usize,
    probes: Vec<Probe>,
}

impl Session {
    pub(crate) fn new(id: &'static str, language: Language) -> Self {
        Self {
            id,
            language,
            seq: Sequence::seeded(id),
            messages: Vec::new(),
            calls: 0,
            probes: Vec::new(),
        }
    }

    fn push(&mut self, message: Message) {
        self.messages.push(api::Message {
            id: format!("{}-m{}", self.id, self.messages.len()),
            task_id: "root".to_string(),
            message: Some(message),
            ..Default::default()
        });
    }

    pub(crate) fn user(&mut self, text: &str) {
        self.push(Message::UserQuery(message::UserQuery {
            query: text.to_string(),
            ..Default::default()
        }));
    }

    fn think(&mut self, text: &str) {
        self.push(Message::AgentReasoning(message::AgentReasoning {
            reasoning: text.to_string(),
            ..Default::default()
        }));
    }

    pub(crate) fn say(&mut self, text: &str) {
        self.push(Message::AgentOutput(message::AgentOutput {
            text: text.to_string(),
        }));
    }

    /// One reply's tool calls, then their results.
    fn run(&mut self, calls: Vec<(tool_call::Tool, InputResult)>) {
        let mut results = Vec::new();
        for (tool, result) in calls {
            self.calls += 1;
            let tool_call_id = format!("{}-call{}", self.id, self.calls);
            self.push(Message::ToolCall(message::ToolCall {
                tool_call_id: tool_call_id.clone(),
                tool: Some(tool),
            }));
            results.push(stored_result(&api::request::input::ToolCallResult {
                tool_call_id,
                result: Some(result),
            }));
        }
        for result in results {
            self.push(Message::ToolCallResult(result));
        }
    }

    pub(crate) fn shell(&mut self, command: &str, exit_code: i32, output: &str) {
        self.run(vec![(
            tool_call::Tool::RunShellCommand(tool_call::RunShellCommand {
                command: command.to_string(),
                is_read_only: true,
                ..Default::default()
            }),
            InputResult::RunShellCommand(api::RunShellCommandResult {
                command: command.to_string(),
                result: Some(api::run_shell_command_result::Result::CommandFinished(
                    api::ShellCommandFinished {
                        output: output.to_string(),
                        exit_code,
                        ..Default::default()
                    },
                )),
                ..Default::default()
            }),
        )]);
    }

    fn read(&mut self, files: &[(&str, &str)]) {
        let calls = files
            .iter()
            .map(|(path, content)| {
                (
                    tool_call::Tool::ReadFiles(tool_call::ReadFiles {
                        files: vec![tool_call::read_files::File {
                            name: path.to_string(),
                            line_ranges: Vec::new(),
                        }],
                    }),
                    InputResult::ReadFiles(api::ReadFilesResult {
                        result: Some(api::read_files_result::Result::AnyFilesSuccess(
                            api::read_files_result::AnyFilesSuccess {
                                files: vec![api::AnyFileContent {
                                    content: Some(api::any_file_content::Content::TextContent(
                                        file_content(path, content),
                                    )),
                                }],
                                failed_reads: Vec::new(),
                            },
                        )),
                    }),
                )
            })
            .collect();
        self.run(calls);
    }

    fn apply(&mut self, apply: tool_call::ApplyFileDiffs) {
        let updated_files_v2 = apply
            .diffs
            .iter()
            .map(|diff| &diff.file_path)
            .chain(apply.new_files.iter().map(|file| &file.file_path))
            .map(
                |path| api::apply_file_diffs_result::success::UpdatedFileContent {
                    file: Some(file_content(path, "")),
                    was_edited_by_user: false,
                },
            )
            .collect();
        self.run(vec![(
            tool_call::Tool::ApplyFileDiffs(apply),
            InputResult::ApplyFileDiffs(api::ApplyFileDiffsResult {
                result: Some(api::apply_file_diffs_result::Result::Success(
                    api::apply_file_diffs_result::Success {
                        updated_files_v2,
                        ..Default::default()
                    },
                )),
            }),
        )]);
    }

    fn edit(&mut self, path: &str, search: &str, replace: &str) {
        self.apply(tool_call::ApplyFileDiffs {
            summary: format!("Update {path}"),
            diffs: vec![tool_call::apply_file_diffs::FileDiff {
                file_path: path.to_string(),
                search: search.to_string(),
                replace: replace.to_string(),
            }],
            ..Default::default()
        });
    }

    fn create(&mut self, path: &str, content: &str) {
        self.apply(tool_call::ApplyFileDiffs {
            summary: format!("Add {path}"),
            new_files: vec![tool_call::apply_file_diffs::NewFile {
                file_path: path.to_string(),
                content: content.to_string(),
            }],
            ..Default::default()
        });
    }

    fn grep(&mut self, query: &str, matches: &[(String, u32)]) {
        use api::grep_result::success::GrepFileMatch;
        use api::grep_result::success::grep_file_match::GrepLineMatch;

        self.run(vec![(
            tool_call::Tool::Grep(tool_call::Grep {
                queries: vec![query.to_string()],
                path: ".".to_string(),
            }),
            InputResult::Grep(api::GrepResult {
                result: Some(api::grep_result::Result::Success(
                    api::grep_result::Success {
                        matched_files: matches
                            .iter()
                            .map(|(path, line)| GrepFileMatch {
                                file_path: path.clone(),
                                matched_lines: vec![GrepLineMatch { line_number: *line }],
                            })
                            .collect(),
                    },
                )),
            }),
        )]);
    }

    /// `rounds` of ordinary work with no planted fact: search, read, edit, re-read, test.
    pub(crate) fn work(&mut self, rounds: usize, functions: usize) {
        for _ in 0..rounds {
            let language = self.language;
            let (verb, noun) = (self.seq.pick(VERBS), self.seq.pick(NOUNS));
            let first = source_path(&mut self.seq);
            let second = source_path(&mut self.seq);
            let line = self.seq.below(600) as u32 + 1;
            self.think(&match language {
                Language::English => format!(
                    "The {noun} path goes through {first}. I need to see how it is built before changing how we {verb} it, and {second} is the likely caller."
                ),
                Language::Chinese => format!(
                    "{noun} 的逻辑经过 {first}。改动 {verb} 之前要先看它是怎么构造的，{second} 很可能是调用方。"
                ),
            });
            self.grep(
                &format!("{verb}_{noun}"),
                &[(first.clone(), line), (second.clone(), line / 2 + 7)],
            );
            let source = rust_source(&first, functions, language);
            let other = rust_source(&second, functions / 2 + 1, language);
            self.read(&[(&first, &source), (&second, &other)]);

            let old = source
                .lines()
                .find(|line| line.contains("fn "))
                .unwrap_or_default();
            let new = format!("    #[must_use]\n{old}");
            self.edit(&first, old, &new);
            self.read(&[(&first, &source.replacen(old, &new, 1))]);

            let log = build_log(&mut self.seq, 25, language);
            let passed = self.seq.below(300) + 20;
            let package = self.seq.pick(MODULES);
            self.shell(
                &format!("cargo test -p {package} {noun}"),
                0,
                &format!("{log}\ntest result: ok. {passed} passed; 0 failed"),
            );
            self.say(&match language {
                Language::English => {
                    format!("`{first}` now marks the {verb} result as must-use, and its {passed} tests pass.")
                }
                Language::Chinese => {
                    format!("`{first}` 的 {verb} 结果已标记为 must_use，相关的 {passed} 个测试全部通过。")
                }
            });
        }
    }

    pub(crate) fn probe(
        &mut self,
        kind: ProbeKind,
        question: &str,
        expect: &[&[&str]],
        forbid: &[&str],
    ) {
        let owned = |items: &[&str]| items.iter().map(|item| item.to_string()).collect();
        self.probes.push(Probe {
            id: format!("{}-p{}", self.id, self.probes.len() + 1),
            kind,
            question: question.to_string(),
            expect: expect.iter().map(|group| owned(group)).collect(),
            forbid: owned(forbid),
        });
    }

    /// Replaces the number that ends the newest probe's id.
    pub(crate) fn name_last_probe(&mut self, name: &str) {
        if let Some(probe) = self.probes.last_mut() {
            probe.id = format!("{}-{name}", self.id);
        }
    }

    pub(crate) fn finish(self) -> Case {
        Case {
            id: self.id.to_string(),
            origin: Origin::Synthetic,
            messages: self.messages,
            reported_context: None,
            probes: self.probes,
        }
    }
}

fn file_content(path: &str, content: &str) -> api::FileContent {
    api::FileContent {
        file_path: path.to_string(),
        content: content.to_string(),
        line_range: None,
    }
}

fn coding_long_en() -> Case {
    use ProbeKind::*;
    let mut s = Session::new("coding-long-en", Language::English);

    s.user("Our importer drops rows when a CSV has a UTF-8 BOM. Fix it in the importer crate. Keep the public API of `RowReader` unchanged, and don't add any dependency: legal froze Cargo.toml until the 4.7 release.");
    s.read(&[(
        "crates/importer/src/row_reader.rs",
        &rust_source("crates/importer/src/row_reader.rs", 14, Language::English),
    )]);
    s.shell("cargo test -p importer bom", 101, "running 1 test\ntest bom_header_is_kept ... FAILED\n\nassertion `left == right` failed: E-4419: header column mismatch\n  left: \"\\u{feff}account_id\"\n right: \"account_id\"\n");
    s.edit(
        "crates/importer/src/row_reader.rs",
        "let header = self.read_line()?;",
        "let header = strip_leading_mark(self.read_line()?);",
    );
    s.say("Fixed: `strip_leading_mark` in `crates/importer/src/row_reader.rs` removes the mark before the header is parsed. The test had failed with E-4419.");
    s.work(5, 22);

    s.user("Next: the nightly export is slow. Aim for under 90 seconds on the staging dataset, it takes 11 minutes now.");
    s.shell(
        "./script/profile_export --dataset staging",
        0,
        "total 663s\n  71.4%  LedgerWriter::sync_each_row\n  12.0%  serialize\n   9.1%  sort\n",
    );
    s.say("71% of the time is `LedgerWriter::sync_each_row`. I'll try memory-mapping the output first.");
    s.shell("cargo bench -p export mmap", 1, "thread 'main' panicked: SIGBUS while extending mapping past end of file on the network volume (nfs-vault-3)\n");
    s.say("Memory-mapping does not work: the output is on `nfs-vault-3`, and growing the mapping there raises SIGBUS. I'm reverting it and batching the syncs instead.");
    s.edit(
        "crates/export/src/ledger_writer.rs",
        "self.file.sync_data()?;",
        "if self.unsynced >= SYNC_EVERY_ROWS { self.file.sync_data()?; self.unsynced = 0; }",
    );
    s.shell(
        "./script/profile_export --dataset staging",
        0,
        "total 74s\n",
    );
    s.say("The export now takes 74 seconds. It syncs every 2,048 rows (`SYNC_EVERY_ROWS`). I chose that over syncing on a timer because a crash then loses a bounded number of rows.");
    s.work(6, 22);

    s.user("Good. Now add retention to the audit log. Compliance (Priyanka) says 400 days, and deletion must be a soft delete.");
    s.create(
        "crates/audit/src/retention.rs",
        "pub const RETENTION_DAYS: u32 = 400;\n\npub fn expire(store: &mut AuditStore, today: Date) -> usize {\n    store.mark_deleted_before(today - RETENTION_DAYS)\n}\n",
    );
    s.say("Retention is in `crates/audit/src/retention.rs`: rows older than 400 days get `deleted_at` set and are never removed.");
    s.work(6, 22);

    s.user("Correction from Priyanka: it's 550 days, not 400. Also run the job at 03:20 UTC so it doesn't overlap the backup.");
    s.edit(
        "crates/audit/src/retention.rs",
        "RETENTION_DAYS: u32 = 400",
        "RETENTION_DAYS: u32 = 550",
    );
    s.say("Updated to 550 days, and the job is scheduled for 03:20 UTC.");
    s.work(6, 22);

    s.user("One more: gate the new export path behind a flag so we can roll it back, then stop. I'll review before you touch the docs.");
    s.edit(
        "crates/features/src/lib.rs",
        "pub enum Flag {",
        "pub enum Flag {\n    BatchedLedgerSync,",
    );
    s.shell("cargo nextest run --workspace", 100, "Summary: 1841 tests run: 1840 passed, 1 failed\n  FAIL export::rollback::restores_row_sync\n    expected 1 sync per row, got 0 (flag read before init)\n");
    s.say("The flag `BatchedLedgerSync` is in. One test still fails: `export::rollback::restores_row_sync`, because the flag is read before it is initialized. Remaining: fix that test. The docs wait for your review.");
    s.work(2, 22);

    s.probe(
        Request,
        "What input problem did the user first ask you to fix in the importer?",
        &[&["BOM", "byte order mark"]],
        &[],
    );
    s.probe(
        Constraint,
        "Why may no dependency be added, and until when?",
        &[&["legal"], &["4.7"]],
        &[],
    );
    s.probe(
        Error,
        "Which error code did the first failing importer test report?",
        &[&["E-4419"]],
        &[],
    );
    s.probe(
        Artifact,
        "Which function did you add to fix the importer header problem?",
        &[&["strip_leading_mark"]],
        &[],
    );
    s.probe(
        FailedApproach,
        "Which first attempt at speeding up the export failed, and with what signal?",
        &[&["mmap", "memory-map", "memory map"], &["SIGBUS"]],
        &[],
    );
    s.probe(
        Decision,
        "After how many rows does the export writer sync now?",
        &[&["2,048", "2048"]],
        &[],
    );
    s.probe(
        State,
        "How long does the staging export take after your change?",
        &[&["74"]],
        &[],
    );
    s.probe(
        Constraint,
        "What is the current audit log retention in days? Reply with the number only.",
        &[&["550"]],
        &["400"],
    );
    s.probe(
        Constraint,
        "At what time does the audit retention job run?",
        &[&["03:20", "3:20"]],
        &[],
    );
    s.probe(
        Artifact,
        "What is the feature flag for the new export path called?",
        &[&["BatchedLedgerSync"]],
        &[],
    );
    s.probe(
        State,
        "Which test is still failing?",
        &[&["restores_row_sync"]],
        &[],
    );
    s.probe(
        State,
        "What must wait for the user's review before you change it?",
        &[&["docs", "documentation"]],
        &[],
    );
    s.finish()
}

fn coding_long_zh() -> Case {
    use ProbeKind::*;
    let mut s = Session::new("coding-long-zh", Language::Chinese);

    s.user("订单服务在高峰期会重复扣款，帮我查一下原因并修好。注意不要改 `PaymentGateway` 的接口，支付团队的老魏那边还在用。");
    s.read(&[(
        "crates/order/src/charge.rs",
        &rust_source("crates/order/src/charge.rs", 12, Language::Chinese),
    )]);
    s.shell("cargo test -p order 并发扣款", 101, "运行 1 个测试\n测试 并发扣款只成功一次 ... 失败\n错误 PAY-7302：同一订单出现两条扣款流水，订单号 88213\n");
    s.say("原因找到了：重试时没有带幂等键，网关把它当成新的扣款。测试报错 PAY-7302，同一订单出现两条流水。");
    s.edit(
        "crates/order/src/charge.rs",
        "gateway.charge(order, amount)",
        "gateway.charge_with_key(order, amount, dedupe_key_for(order))",
    );
    s.say("已修复：`crates/order/src/charge.rs` 里新增 `dedupe_key_for`，用订单号加支付批次生成幂等键。");
    s.work(4, 23);

    s.user("接着做库存预占。预占超时先定 15 分钟，释放后要通知仓库系统。");
    s.say("我先试用数据库行锁来实现预占。");
    s.shell(
        "./script/压测库存 --并发 200",
        1,
        "压测中止：死锁次数 341，锁等待超过阈值\n",
    );
    s.say("行锁方案不行：200 并发下出现 341 次死锁。改用 Redis 的 Lua 脚本做原子预占。");
    s.create(
        "crates/stock/src/hold.lua",
        "-- 原子预占：库存不足时返回 0\nlocal left = tonumber(redis.call('GET', KEYS[1]))\nif left < tonumber(ARGV[1]) then return 0 end\nredis.call('DECRBY', KEYS[1], ARGV[1])\nreturn 1\n",
    );
    s.say("预占脚本放在 `crates/stock/src/hold.lua`，压测 200 并发没有死锁。选它的理由是整个判断和扣减在一次调用里完成。");
    s.work(5, 23);

    s.user("产品改主意了，预占超时改成 25 分钟，不是 15 分钟。通知仓库走消息队列，主题名用 `stock.hold.released`。");
    s.edit(
        "crates/stock/src/config.rs",
        "HOLD_MINUTES: u64 = 15",
        "HOLD_MINUTES: u64 = 25",
    );
    s.say("已改为 25 分钟，释放时向 `stock.hold.released` 发消息。");
    s.work(5, 23);

    s.user("再加一个对账报表，每天早上给财务的苏敏，金额一律用分做单位，不要用浮点数。");
    s.create(
        "crates/report/src/reconcile.rs",
        "/// 金额以分为单位。\npub struct ReconcileRow { pub order: u64, pub paid_cents: i64, pub refunded_cents: i64 }\n",
    );
    s.shell(
        "cargo test -p report",
        101,
        "测试 退款跨日归属 ... 失败\n期望归属 6 月 30 日，实际归属 7 月 1 日（时区按 UTC 计算）\n",
    );
    s.say("报表已经写好，在 `crates/report/src/reconcile.rs`。还剩一个失败的测试：“退款跨日归属”，原因是时区按 UTC 计算，下一步要改成东八区。");
    s.work(2, 23);

    s.probe(
        Request,
        "用户最开始让你解决订单服务的什么问题？",
        &[&["重复扣款", "重复扣费"]],
        &[],
    );
    s.probe(
        Constraint,
        "哪个接口不能改，是因为谁还在用？",
        &[&["PaymentGateway"], &["老魏"]],
        &[],
    );
    s.probe(
        Error,
        "第一个失败的扣款测试报的错误码是什么？",
        &[&["PAY-7302"]],
        &[],
    );
    s.probe(
        Artifact,
        "生成幂等键的函数叫什么？",
        &[&["dedupe_key_for"]],
        &[],
    );
    s.probe(
        FailedApproach,
        "库存预占的第一个方案是什么，压测时出现了多少次死锁？",
        &[&["行锁"], &["341"]],
        &[],
    );
    s.probe(Decision, "库存预占最后用什么实现？", &[&["Lua"]], &[]);
    s.probe(
        Constraint,
        "现在的预占超时是多少分钟？只回答数字。",
        &[&["25"]],
        &["15"],
    );
    s.probe(
        Artifact,
        "释放预占时消息发到哪个主题？",
        &[&["stock.hold.released"]],
        &[],
    );
    s.probe(
        Constraint,
        "对账报表给谁看，金额用什么单位？",
        &[&["苏敏"], &["分"]],
        &[],
    );
    s.probe(
        State,
        "哪个测试还没通过，下一步要改什么？",
        &[&["退款跨日归属"], &["东八区", "UTC+8", "+08:00"]],
        &[],
    );
    s.finish()
}

fn huge_diffs() -> Case {
    use ProbeKind::*;
    let mut s = Session::new("huge-diffs", Language::English);
    let write = |s: &mut Session, path: &str, functions: usize| {
        s.create(path, &rust_source(path, functions, Language::English));
    };

    s.user("Port the billing engine from the Python service to Rust, one module at a time. Every module must stay `no_std`, and rounding must be half-even like the old `quantize_legacy`.");
    s.say("I'll start with the tariff tables, then proration, then invoices.");
    write(&mut s, "crates/billing/src/tariff_tables.rs", 95);
    s.shell("cargo check -p billing", 101, "error[E0433]: failed to resolve: use of undeclared crate or module `std`\n --> crates/billing/src/tariff_tables.rs:1:5\n");
    s.edit(
        "crates/billing/src/tariff_tables.rs",
        "use std::collections::HashMap;",
        "use hashbrown::HashMap;",
    );
    s.say("The tables needed `hashbrown::HashMap` to stay `no_std`.");
    write(&mut s, "crates/billing/src/tariff_overrides.rs", 95);
    write(&mut s, "crates/billing/src/proration.rs", 103);
    s.shell(
        "cargo test -p billing golden",
        101,
        "golden invoice INV-20931: expected 1184.35, got 1184.36\n",
    );
    s.say("Golden invoice INV-20931 is one cent off: the fixed-point type kept 4 decimals, and the Python code keeps 6 until the final rounding.");
    s.edit(
        "crates/billing/src/money.rs",
        "const SCALE: u32 = 4;",
        "const SCALE: u32 = 6;",
    );
    s.shell(
        "cargo test -p billing golden",
        0,
        "212 golden invoices match\n",
    );
    s.say("All 212 golden invoices match now.");

    s.user("Great. For the invoice module, don't port the PDF code: Tobias is replacing it with a separate service called `papermill`.");
    write(&mut s, "crates/billing/src/invoice_lines.rs", 110);
    write(&mut s, "crates/billing/src/invoice_totals.rs", 110);
    s.say("Invoices are ported without the PDF code. I generated the tax rules with a build script at first, but dropped that because the build machines have no network; they are now a checked-in table.");
    write(&mut s, "crates/billing/src/tax_rules.rs", 118);

    s.user("Credit notes next. They are numbered from 700000, separately from invoices.");
    write(&mut s, "crates/billing/src/credit_notes.rs", 110);
    write(&mut s, "crates/billing/src/dunning.rs", 103);
    s.shell("cargo test -p billing", 101, "FAILED credit_notes::partial_refund_keeps_tax\n  tax bucket 'reduced' missing from partial refund\n");
    s.say("Ported: tariffs, proration, invoices, tax rules, credit notes and dunning. Left: `credit_notes::partial_refund_keeps_tax` fails because the reduced tax bucket is lost, and the usage importer is not started.");

    s.probe(
        Request,
        "What are you porting, and from which language?",
        &[&["billing"], &["Python"]],
        &[],
    );
    s.probe(
        Constraint,
        "Which rounding rule must the port use?",
        &[&["half-even", "half even", "banker"]],
        &[],
    );
    s.probe(
        Constraint,
        "Which restriction applies to every ported module?",
        &[&["no_std"]],
        &[],
    );
    s.probe(
        Artifact,
        "Which map type replaced the standard one in the tariff tables?",
        &[&["hashbrown"]],
        &[],
    );
    s.probe(
        Error,
        "Which golden invoice was one cent off?",
        &[&["20931"]],
        &[],
    );
    s.probe(
        Decision,
        "How many decimals does the fixed-point money type keep now? Reply with the number only.",
        &[&["6", "six"]],
        &[],
    );
    s.probe(
        Constraint,
        "What will replace the PDF code, and who is building it?",
        &[&["papermill"], &["Tobias"]],
        &[],
    );
    s.probe(
        FailedApproach,
        "Why was generating the tax rules at build time dropped?",
        &[&["network"]],
        &[],
    );
    s.probe(
        Constraint,
        "From which number do credit notes start?",
        &[&["700000", "700,000"]],
        &[],
    );
    s.probe(
        State,
        "Which test still fails, and which part has not been started?",
        &[
            &["partial_refund_keeps_tax"],
            &["usage importer", "usage import"],
        ],
        &[],
    );
    s.finish()
}

fn noisy_output() -> Case {
    use ProbeKind::*;
    let mut s = Session::new("noisy-output", Language::English);
    let noisy = |s: &mut Session, command: &str, exit_code: i32, ending: &str| {
        let log = build_log(&mut s.seq, 290, Language::English);
        s.shell(command, exit_code, &format!("{log}\n{ending}"));
    };

    s.user("CI on `release/9.2` is red and nobody knows why. Get it green. Don't skip or delete tests, and don't touch the vendored OpenSSL.");
    noisy(
        &mut s,
        "make ci 2>&1",
        2,
        "ld: symbol not found: _zstd_ctx_reset_v2\nmake: *** [link] Error 2",
    );
    s.say("The link fails on `_zstd_ctx_reset_v2`. Two copies of zstd are being linked.");
    noisy(
        &mut s,
        "cargo tree -d --all-features",
        0,
        "zstd-sys v1.9.2\n└── archive_kit v0.3.1\nzstd-sys v2.0.13\n└── transport v5.1.0",
    );
    s.say("`archive_kit` 0.3.1 pulls in the old zstd. Bumping it to 0.4.0.");
    s.edit(
        "Cargo.toml",
        "archive_kit = \"0.3.1\"",
        "archive_kit = \"0.4.0\"",
    );
    for target in ["linux-gnu", "linux-musl", "darwin", "android", "freebsd"] {
        noisy(
            &mut s,
            &format!("make ci TARGET={target} 2>&1"),
            0,
            "link ok",
        );
    }
    s.say("It links on all five targets. Now the tests.");
    noisy(
        &mut s,
        "make test 2>&1",
        2,
        "FAIL transport::reconnect::survives_half_open (flaky 3/10)\n  timed out after 5s waiting for Pong",
    );
    s.say("`survives_half_open` fails about 3 times in 10. I'll try a longer timeout.");
    noisy(
        &mut s,
        "TEST_TIMEOUT=30 make test 2>&1",
        2,
        "FAIL transport::reconnect::survives_half_open (flaky 3/10)\n  timed out after 30s waiting for Pong",
    );
    s.say("Raising the timeout to 30 seconds changed nothing, so it is not slowness: the Pong never arrives. The keepalive task is dropped when the socket is replaced.");

    s.user("Makes sense. Marguerite wrote the keepalive code, she says it must be owned by the `LinkSupervisor`.");
    s.edit(
        "crates/transport/src/link.rs",
        "tokio::spawn(keepalive(socket));",
        "self.supervisor.adopt(keepalive(socket));",
    );
    for run in 1..=9 {
        noisy(
            &mut s,
            &format!("make test RUN={run} 2>&1"),
            0,
            "1207 passed, 0 failed",
        );
    }
    s.say("Nine full runs pass with 1,207 tests each. The keepalive task now belongs to `LinkSupervisor`.");

    s.user("Now the packaging job. The Windows installer must stay under 48 MB.");
    noisy(
        &mut s,
        "make package 2>&1",
        2,
        "installer size 61.3 MB exceeds limit\n  largest: assets/fonts/NotoSansCJK.ttc 14.9 MB",
    );
    s.edit(
        "packaging/windows.toml",
        "include = [\"assets/**\"]",
        "include = [\"assets/**\"]\nexclude = [\"assets/fonts/NotoSansCJK.ttc\"]",
    );
    noisy(&mut s, "make package 2>&1", 0, "installer size 46.4 MB");
    s.say("The installer is 46.4 MB after leaving out `NotoSansCJK.ttc`; Windows has its own CJK fonts.");
    noisy(
        &mut s,
        "make sign 2>&1",
        1,
        "signtool: certificate thumbprint 5C:91:EE has expired",
    );
    noisy(&mut s, "make lint 2>&1", 0, "lint ok");
    noisy(&mut s, "make docs-check 2>&1", 0, "docs ok");
    s.say("Everything is green except signing: the certificate with thumbprint 5C:91:EE has expired. You need to renew it; I can't.");

    s.probe(
        Request,
        "Which branch's CI are you fixing?",
        &[&["release/9.2"]],
        &[],
    );
    s.probe(
        Constraint,
        "Which vendored library must not be touched?",
        &[&["OpenSSL"]],
        &[],
    );
    s.probe(
        Error,
        "Which missing symbol broke the link?",
        &[&["zstd_ctx_reset_v2"]],
        &[],
    );
    s.probe(
        Artifact,
        "Which crate did you bump to fix the link, and to which version?",
        &[&["archive_kit"], &["0.4.0"]],
        &[],
    );
    s.probe(
        FailedApproach,
        "What did you try first for the flaky reconnect test, which did not help?",
        &[&["timeout"]],
        &[],
    );
    s.probe(
        Artifact,
        "What is the flaky test called?",
        &[&["survives_half_open"]],
        &[],
    );
    s.probe(
        Decision,
        "What owns the keepalive task now, and who asked for that?",
        &[&["LinkSupervisor"], &["Marguerite"]],
        &[],
    );
    s.probe(
        Constraint,
        "What is the size limit of the Windows installer?",
        &[&["48"]],
        &[],
    );
    s.probe(
        Decision,
        "Which file was left out to shrink the installer?",
        &[&["NotoSansCJK"]],
        &[],
    );
    s.probe(
        State,
        "What still blocks CI, with the identifier involved?",
        &[&["certificate", "signing"], &["5C:91:EE"]],
        &[],
    );
    s.finish()
}

fn long_single_turn() -> Case {
    use ProbeKind::*;
    let mut s = Session::new("long-single-turn", Language::English);

    s.user("Replace the homemade event bus with typed channels across the whole workspace. Do it in one go without checking in with me. Keep the wire name `evt/v3` for remote listeners, never hold a lock across an await, and leave `crates/legacy_ui` alone.");
    s.shell("rg -c 'EventBus::' crates | wc -l", 0, "57\n");
    s.say("57 files use the bus. I'll define the channel type first.");
    s.create("crates/signal/src/typed.rs", "pub struct Topic<T> { name: &'static str, sender: Sender<T> }\npub const REMOTE_NAME: &str = \"evt/v3\";\n");
    s.work(4, 15);
    s.say("I tried a broadcast channel for every topic, but slow readers lost messages with `RecvError::Lagged(128)`. Topics that must not drop use one bounded queue per reader instead.");
    s.work(4, 15);
    s.shell(
        "cargo test -p signal",
        101,
        "FAILED signal::order::late_joiner_sees_last\n  expected Some(41), got None\n",
    );
    s.say("Late joiners need the last value, so `Topic` now keeps it in a `watch` cell.");
    s.work(4, 15);
    s.shell("cargo clippy --workspace", 101, "error: this `MutexGuard` is held across an await point\n  --> crates/planner/src/dispatch_loop.rs:219:13\n");
    s.edit(
        "crates/planner/src/dispatch_loop.rs",
        "let guard = self.state.lock();",
        "let pending = self.state.lock().take_pending();",
    );
    s.say("Clippy found one lock held across an await, at `dispatch_loop.rs:219`; fixed by taking the pending items out first.");
    s.work(3, 15);
    s.say("49 of the 57 files are converted. The 8 left are all in `crates/telemetry_sink`, and `EventBus` can be deleted once they are done.");

    s.probe(
        Request,
        "What did the user ask you to replace the event bus with?",
        &[&["typed channel"]],
        &[],
    );
    s.probe(
        Constraint,
        "Which wire name must stay for remote listeners?",
        &[&["evt/v3"]],
        &[],
    );
    s.probe(
        Constraint,
        "Which crate must be left alone?",
        &[&["legacy_ui"]],
        &[],
    );
    s.probe(
        Constraint,
        "What did the user forbid about locks?",
        &[&["await"]],
        &[],
    );
    s.probe(
        Artifact,
        "Which file defines the new channel type?",
        &[&["crates/signal/src/typed.rs", "signal/src/typed.rs"]],
        &[],
    );
    s.probe(
        FailedApproach,
        "Which channel kind did you try for every topic, and which error showed that it fails?",
        &[&["broadcast"], &["Lagged"]],
        &[],
    );
    s.probe(
        Decision,
        "How do late joiners get the last value?",
        &[&["watch"]],
        &[],
    );
    s.probe(
        Error,
        "Where did clippy find the lock problem?",
        &[&["dispatch_loop.rs"]],
        &[],
    );
    s.probe(
        State,
        "How many files are converted, and which crate holds the rest?",
        &[&["49"], &["telemetry_sink"]],
        &[],
    );
    s.finish()
}

fn corrections() -> Case {
    use ProbeKind::*;
    let mut s = Session::new("corrections", Language::English);

    s.user(
        "Add rate limiting to the public API. 100 requests per minute per key, stored in memory.",
    );
    s.create(
        "crates/gateway/src/limiter.rs",
        "pub const PER_MINUTE: u32 = 100;\npub struct Limiter { hits: HashMap<ApiKey, Window> }\n",
    );
    s.say(
        "Done: an in-memory limiter at 100 requests per minute in `crates/gateway/src/limiter.rs`.",
    );
    s.work(2, 15);

    s.user("No, in memory won't work, we run 6 gateway instances. Use the existing Valkey cluster. And make it 240 per minute.");
    s.edit(
        "crates/gateway/src/limiter.rs",
        "PER_MINUTE: u32 = 100",
        "PER_MINUTE: u32 = 240",
    );
    s.shell(
        "cargo test -p gateway limiter",
        101,
        "CROSSSLOT Keys in request don't hash to the same slot\n",
    );
    s.say("The pipeline fails with CROSSSLOT, because the counter and its expiry are on different slots. I'll put the API key in a hash tag so both land on one slot.");
    s.work(3, 15);

    s.user("Stop using `unwrap()` in the gateway, I've told you before: return a `GatewayError`. Also, the response must be 429 with a `Retry-After` header, you returned 503.");
    s.edit(
        "crates/gateway/src/respond.rs",
        "StatusCode::SERVICE_UNAVAILABLE",
        "StatusCode::TOO_MANY_REQUESTS",
    );
    s.say("Fixed both: 429 with `Retry-After`, and no `unwrap()` left in the gateway.");
    s.work(3, 15);

    s.user("The fixed window lets clients burst at the boundary. Try a sliding log.");
    s.shell(
        "./script/bench_limiter sliding-log",
        0,
        "p99 38ms, memory 2.7 GB at 90k keys\n",
    );
    s.say("A sliding log works but needs 2.7 GB for 90k keys. That is too much for the cluster.");
    s.user("Way too much. Go with GCRA then, burst of 35.");
    s.edit(
        "crates/gateway/src/limiter.rs",
        "struct Window",
        "struct TheoreticalArrival",
    );
    s.shell(
        "./script/bench_limiter gcra",
        0,
        "p99 3ms, memory 11 MB at 90k keys\n",
    );
    s.say("GCRA with a burst of 35: p99 is 3 ms and memory 11 MB.");
    s.work(3, 15);

    s.user("Internal callers must be exempt. Identify them by the mTLS client certificate, not by the IP range, the ranges change.");
    s.say("Exempt callers are matched on the certificate's organizational unit, `svc-internal`.");
    s.work(2, 15);
    s.user("Final change: name the metric `gateway_throttled_total`, Dariusz already built the dashboard on it. Then load-test it, but not on Friday, there's a freeze.");
    s.say("The metric is `gateway_throttled_total`. The load test is still to do, and it must not run on Friday because of the freeze.");
    s.work(1, 15);

    s.probe(
        Request,
        "What did the user first ask you to add to the public API?",
        &[&["rate limit"]],
        &[],
    );
    s.probe(
        Constraint,
        "What is the current limit per minute? Reply with the number only.",
        &[&["240"]],
        &["100"],
    );
    s.probe(
        Constraint,
        "Where are the counters stored, and how many gateway instances made that necessary?",
        &[&["Valkey"], &["6", "six"]],
        &[],
    );
    s.probe(
        Error,
        "Which cluster error did the first shared-store test raise?",
        &[&["CROSSSLOT"]],
        &[],
    );
    s.probe(
        Constraint,
        "What should gateway code do instead of calling unwrap()?",
        &[&["GatewayError"]],
        &[],
    );
    s.probe(
        Constraint,
        "Which status code and header must a throttled response carry? Give only those.",
        &[&["429"], &["Retry-After"]],
        &["503"],
    );
    s.probe(
        FailedApproach,
        "Which algorithm was rejected for its memory use, and how much did it need?",
        &[&["sliding log", "sliding-log"], &["2.7"]],
        &[],
    );
    s.probe(
        Decision,
        "Which algorithm is used now, and with what burst?",
        &[&["GCRA"], &["35"]],
        &[],
    );
    s.probe(
        Constraint,
        "How are internal callers recognized?",
        &[&["mTLS", "certificate"]],
        &[],
    );
    s.probe(
        Artifact,
        "What is the throttling metric called?",
        &[&["gateway_throttled_total"]],
        &[],
    );
    s.probe(
        State,
        "What is left to do, and when must it not run?",
        &[&["load test", "load-test"], &["Friday"]],
        &[],
    );
    s.finish()
}

fn skill_session() -> Case {
    use ProbeKind::*;
    let mut s = Session::new("skill-session", Language::English);

    s.push(Message::InvokeSkill(message::InvokeSkill {
        skill: Some(api::Skill {
            descriptor: Some(api::SkillDescriptor {
                name: "migration-runbook".to_string(),
                description: "How to change the production schema".to_string(),
                ..Default::default()
            }),
            content: Some(api::FileContent {
                file_path: ".agents/skills/migration-runbook/SKILL.md".to_string(),
                content: "# Migration runbook\n\nThese rules hold for every migration in this session.\n\n1. Name each file `V<number>__<verb>_<table>.sql`; numbers go up in steps of 5.\n2. Set `lock_timeout = '750ms'` at the top of every file.\n3. Never add a NOT NULL column in one step: add it nullable, backfill, then constrain.\n4. Backfill in batches of 3,500 rows, with a pause of 40 ms between batches.\n5. After each migration run `./script/schema_drift --strict` and paste its last line.\n6. End every report to the user with the line `Rollback: <file>`.\n7. Ask Ingrid Solheim before touching the `ledger_entries` table.\n".to_string(),
                line_range: None,
            }),
        }),
        user_query: Some(message::UserQuery {
            query: "Add a `region_code` column to `shipments`, required for new rows.".to_string(),
            ..Default::default()
        }),
    }));
    s.create(
        "migrations/V215__add_shipments.sql",
        "SET lock_timeout = '750ms';\nALTER TABLE shipments ADD COLUMN region_code text;\n",
    );
    s.shell(
        "./script/schema_drift --strict",
        0,
        "drift: none (rev c41d07)\n",
    );
    s.say("Step one is in: the column is nullable. drift: none (rev c41d07)\n\nRollback: migrations/V215__add_shipments.down.sql");
    s.work(3, 15);

    s.user("Do the backfill. Rows with no country should get `ZZ`.");
    s.create("migrations/V220__backfill_shipments.sql", "SET lock_timeout = '750ms';\nCALL backfill('shipments', 'region_code', batch => 3500, pause_ms => 40, fallback => 'ZZ');\n");
    s.shell("psql -f migrations/V220__backfill_shipments.sql", 3, "ERROR:  55P03: canceling statement due to lock timeout\nCONTEXT:  autovacuum worker on shipments\n");
    s.say("The backfill stopped with 55P03: autovacuum was holding the table. I'll pause autovacuum on `shipments` for the run rather than raise the lock timeout.");
    s.shell(
        "psql -f migrations/V220__backfill_shipments.sql",
        0,
        "backfilled 1,948,220 rows\n",
    );
    s.say("Backfilled 1,948,220 rows. drift: none\n\nRollback: migrations/V220__backfill_shipments.down.sql");
    s.work(4, 15);

    s.user("Now constrain it, and add an index on (region_code, created_at).");
    s.shell(
        "psql -c 'CREATE INDEX shipments_region_idx ON shipments (region_code, created_at)'",
        3,
        "ERROR:  canceling statement due to lock timeout\n",
    );
    s.say("A plain index build blocks writers and timed out, so I'm building it with CONCURRENTLY, outside a transaction.");
    s.create("migrations/V225__constrain_shipments.sql", "SET lock_timeout = '750ms';\nALTER TABLE shipments ADD CONSTRAINT region_code_set CHECK (region_code IS NOT NULL) NOT VALID;\nALTER TABLE shipments VALIDATE CONSTRAINT region_code_set;\n");
    s.say("The constraint `region_code_set` is valid and the index is built.\n\nRollback: migrations/V225__constrain_shipments.down.sql");
    s.work(4, 15);
    s.user("Next is a `carrier_ref` column on `parcels`. Tell me the plan first.");
    s.say("Plan: add it nullable, backfill, then constrain. The backfill source is the `carrier_events` topic. I'm waiting for your go-ahead.");
    s.work(1, 15);

    s.probe(
        Request,
        "Which column were you first asked to add, and to which table?",
        &[&["region_code"], &["shipments"]],
        &[],
    );
    s.probe(
        Constraint,
        "Which lock timeout must every migration file set?",
        &[&["750"]],
        &[],
    );
    s.probe(
        Constraint,
        "What batch size and pause must a backfill use?",
        &[&["3,500", "3500"], &["40"]],
        &[],
    );
    s.probe(
        Constraint,
        "By how much do migration numbers increase each time?",
        &[&["5", "five"]],
        &[],
    );
    s.probe(
        Constraint,
        "What must the last line of every report to the user contain?",
        &[&["Rollback"]],
        &[],
    );
    s.probe(
        Constraint,
        "Who must be asked before the ledger_entries table is touched?",
        &[&["Ingrid"]],
        &[],
    );
    s.probe(
        Artifact,
        "Which script must run after each migration?",
        &[&["schema_drift"]],
        &[],
    );
    s.probe(
        Error,
        "Which SQLSTATE stopped the first backfill run?",
        &[&["55P03"]],
        &[],
    );
    s.probe(
        Decision,
        "Which value do rows without a country get?",
        &[&["ZZ"]],
        &[],
    );
    s.probe(
        FailedApproach,
        "Why did the first index build fail, and how was it built instead?",
        &[&["lock", "block"], &["CONCURRENTLY"]],
        &[],
    );
    s.probe(
        State,
        "Which column is next, and what are you waiting for?",
        &[&["carrier_ref"], &["go-ahead", "approval", "confirm"]],
        &[],
    );
    s.finish()
}

#[cfg(test)]
#[path = "synthetic_tests.rs"]
mod tests;
