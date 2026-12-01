//! Economics and health (decision D107): what the three planes spent and how reliably they ran
//! over the last local days. What was spent is the read model's (decision D121,
//! `read_model::economics`), the same `inspect_system` and the day's strip count: chat from its
//! turn log, the Principal from the decision journal, the workers from the audit log. How the
//! planes ran is read beside it: the Principal's model calls, tools, and nudges from its
//! activations' logs, the workers' tools and the harness's notes from the audit log, finished
//! tasks from the ledger. Read-only.

use std::collections::BTreeMap;

use chrono::{DateTime, Local, NaiveDate, Utc};
use nypi_board_proto::{DailyBucket, ModelMetrics, PlaneMetrics, ReliabilityMetrics, Telemetry, ToolMetrics};
use nypi_core::config::{Paths, Settings};
use nypi_core::ledger::{Ledger, TaskState};
use nypi_core::principal::{self, ActivationEvent};
use nypi_core::read_model::audit::{Note, ms_of};
use nypi_core::read_model::traces::Act;
use nypi_core::read_model::{Plane, ReadCache, Usage, economics};

/// Spending and calls, summed.
#[derive(Default)]
struct Tally {
    calls: u32,
    usage: Usage,
    latency_sum: u64,
    latency_calls: u64,
    errors: u32,
    timeouts: u32,
}

impl Tally {
    fn call(&mut self, usage: &Usage, latency_ms: Option<u64>, error: bool) {
        self.calls += 1;
        self.usage.add(usage);
        if let Some(ms) = latency_ms.filter(|ms| *ms > 0) {
            self.latency_sum += ms;
            self.latency_calls += 1;
        }
        self.errors += u32::from(error);
    }

    fn average(&self) -> Option<u64> {
        (self.latency_calls > 0).then(|| self.latency_sum / self.latency_calls)
    }
}

#[derive(Default)]
struct ToolTally {
    planes: Vec<String>,
    calls: u32,
    errors: u32,
    timeouts: u32,
    durations: Vec<u64>,
}

impl ToolTally {
    fn call(&mut self, plane: &str, duration_ms: Option<u64>, error: bool, timed_out: bool) {
        if !self.planes.iter().any(|known| known == plane) {
            self.planes.push(plane.to_string());
        }
        self.calls += 1;
        self.errors += u32::from(error);
        self.timeouts += u32::from(timed_out);
        self.durations.extend(duration_ms);
    }
}

/// The nearest-rank percentile of sorted `values`.
fn percentile(values: &[u64], pct: f64) -> u64 {
    if values.is_empty() {
        return 0;
    }
    let rank = ((pct / 100.0) * values.len() as f64).ceil() as usize;
    values[rank.clamp(1, values.len()) - 1]
}

fn pct(part: u32, whole: u32) -> f64 {
    if whole == 0 { 0.0 } else { f64::from(part) * 100.0 / f64::from(whole) }
}

/// The local days of the window, oldest first, and where a time falls among them.
struct Days {
    first: NaiveDate,
    count: i64,
    start_ms: i64,
}

impl Days {
    fn new(now: DateTime<Utc>, count: u32) -> Days {
        let count = i64::from(count.max(1));
        let first = now.with_timezone(&Local).date_naive() - chrono::Duration::days(count - 1);
        let start_ms = first
            .and_hms_opt(0, 0, 0)
            .and_then(|start| start.and_local_timezone(Local).earliest())
            .map_or(now.timestamp_millis() - count * 86_400_000, |start| start.timestamp_millis());
        Days { first, count, start_ms }
    }

    fn of(&self, ms: i64) -> Option<usize> {
        let day = DateTime::<Utc>::from_timestamp_millis(ms)?.with_timezone(&Local).date_naive();
        let index = (day - self.first).num_days();
        (0..self.count).contains(&index).then_some(index as usize)
    }

    fn of_text(&self, at: &str) -> Option<usize> {
        ms_of(at).and_then(|ms| self.of(ms))
    }
}

fn add_tokens(bucket: &mut DailyBucket, usage: &Usage) {
    bucket.input_tokens += usage.input_tokens;
    bucket.cache_read_tokens += usage.cache_read_tokens;
    bucket.cache_write_tokens += usage.cache_write_tokens;
    bucket.output_tokens += usage.output_tokens;
}

pub fn build(
    reads: &ReadCache,
    paths: &Paths,
    _settings: &Settings,
    days: u32,
    dropped: u64,
    now: DateTime<Utc>,
) -> Telemetry {
    let window = Days::new(now, days);
    let mut daily: Vec<DailyBucket> = (0..window.count)
        .map(|n| DailyBucket {
            day: (window.first + chrono::Duration::days(n)).format("%Y-%m-%d").to_string(),
            ..Default::default()
        })
        .collect();
    let (mut chat, mut principal_plane, mut worker) = (Tally::default(), Tally::default(), Tally::default());
    let mut models: BTreeMap<String, Tally> = BTreeMap::new();
    let mut tools: BTreeMap<String, ToolTally> = BTreeMap::new();
    let mut reliability = ReliabilityMetrics { dropped, ..Default::default() };

    // What every plane spent, counted as the read model counts it. A Principal's spend is a
    // whole activation's: its calls and their times are counted from its log below.
    for spend in economics::spends(reads, paths, window.start_ms, now.timestamp_millis() + 1) {
        let Some(day) = window.of(spend.at) else { continue };
        let bucket = &mut daily[day];
        add_tokens(bucket, &spend.usage);
        match spend.plane {
            Plane::Chat => {
                bucket.chat_cost += spend.usage.cost;
                bucket.turns += 1;
                chat.call(&spend.usage, spend.latency_ms, false);
                if !spend.model.is_empty() {
                    models.entry(spend.model.clone()).or_default().call(&spend.usage, spend.latency_ms, false);
                }
            }
            Plane::Principal => {
                bucket.principal_cost += spend.usage.cost;
                bucket.activations += 1;
                principal_plane.usage.add(&spend.usage);
                if !spend.model.is_empty() {
                    models.entry(spend.model.clone()).or_default().usage.add(&spend.usage);
                }
            }
            Plane::Worker => {
                bucket.worker_cost += spend.usage.cost;
                bucket.errors += u32::from(spend.error);
                worker.call(&spend.usage, spend.latency_ms, spend.error);
                if !spend.model.is_empty() {
                    models.entry(spend.model.clone()).or_default().call(&spend.usage, spend.latency_ms, spend.error);
                }
            }
        }
    }
    // Chat's reads.
    for turn in nypi_core::chat::turns(paths).iter() {
        let Some(day) = window.of_text(&turn.at) else { continue };
        for call in &turn.tool_calls {
            tools.entry(call.name.clone()).or_default().call(
                "chat",
                Some(call.duration_ms),
                call.is_error,
                call.timed_out,
            );
            chat.errors += u32::from(call.is_error);
            chat.timeouts += u32::from(call.timed_out);
            daily[day].errors += u32::from(call.is_error);
        }
    }

    // ... and its model calls, tools, nudges, and reviews, from the activations' own logs.
    let mut read = std::collections::HashSet::new();
    for line in principal::activation_index(paths).iter() {
        let recent = ms_of(&line.at).is_some_and(|at| at >= window.start_ms);
        if line.state != "created" || !recent || !read.insert(line.id.clone()) {
            continue;
        }
        let Some(act) = Act::of(&line.id, principal::read_activation(paths, &line.id)) else { continue };
        let mut started = false;
        for event in &act.events {
            match event {
                ActivationEvent::Started { .. } => started = true,
                ActivationEvent::AssistantTurn { at, stop_reason, model, duration_ms, .. } => {
                    let error = stop_reason == "error";
                    // Its spending is the journal's, counted above; here only the call, its time,
                    // its error.
                    principal_plane.call(&Usage::default(), Some(*duration_ms), error);
                    if !model.is_empty() {
                        models.entry(model.clone()).or_default().call(&Usage::default(), Some(*duration_ms), error);
                    }
                    if error && let Some(day) = window.of_text(at) {
                        daily[day].errors += 1;
                    }
                }
                ActivationEvent::ToolResult { at, tool, output, duration_ms, is_error, .. } => {
                    let timed_out = output.to_lowercase().contains("timed out");
                    tools.entry(tool.clone()).or_default().call("principal", Some(*duration_ms), *is_error, timed_out);
                    principal_plane.errors += u32::from(*is_error);
                    principal_plane.timeouts += u32::from(timed_out);
                    if *is_error && let Some(day) = window.of_text(at) {
                        daily[day].errors += 1;
                    }
                }
                ActivationEvent::Nudged { .. } => reliability.principal_nudges += 1,
                _ => {}
            }
        }
        // A review that was joined into another has no run of its own.
        if started
            && matches!(
                act.trigger,
                Some(principal::Trigger::TaskSettled(_) | principal::Trigger::TaskSettledBatch { .. })
            )
        {
            reliability.reviews += 1;
            let sent_back = act.events.iter().any(|event| {
                matches!(event, ActivationEvent::ToolResult { tool, is_error: false, .. } if tool == "continue_task")
            });
            reliability.review_rejections += u32::from(sent_back);
        }
    }

    // The workers' tools, and what the harness did for every plane, from the audit log.
    let audit = reads.audit_scan(&paths.audit(), now.timestamp_millis(), window.start_ms);
    for tool in &audit.tools {
        let Some(day) = window.of(tool.at) else { continue };
        tools.entry(tool.name.clone()).or_default().call("worker", tool.duration_ms, tool.is_error, tool.timed_out);
        worker.errors += u32::from(tool.is_error);
        worker.timeouts += u32::from(tool.timed_out);
        daily[day].errors += u32::from(tool.is_error);
    }
    for note in &audit.harness {
        if window.of(note.at).is_none() {
            continue;
        }
        match &note.note {
            Note::Retry { attempt: 1, .. } => reliability.retries += 1,
            Note::RetryEnd { success: true, .. } => reliability.retries_recovered += 1,
            Note::Compaction { .. } => reliability.compactions += 1,
            _ => {}
        }
    }
    reliability.guardian_auto_approved = audit.guardian_auto_approved;
    reliability.guardian_escalated = audit.guardian_escalated;
    reliability.guardian_reviews = audit.guardian_auto_approved + audit.guardian_escalated;
    reliability.fabric_calls = audit.fabric_calls;
    reliability.fabric_errors = audit.fabric_errors;
    reliability.recovery_pct = (reliability.retries > 0)
        .then(|| pct(reliability.retries_recovered.min(reliability.retries), reliability.retries));

    // Tasks that finished, and those that changed a file nothing checked afterwards.
    for task in Ledger::new(paths.ledger()).load().values() {
        let Some(day) = window.of_text(&task.heartbeat_at) else { continue };
        match task.state {
            TaskState::Done => {
                daily[day].tasks_done += 1;
                let unchecked = nypi_core::evidence::task_steps(reads, paths, &task.id)
                    .is_some_and(|steps| nypi_core::evidence::manifest(&steps, "").unchecked_change());
                reliability.unchecked_changes += u32::from(unchecked);
            }
            TaskState::Failed => daily[day].tasks_failed += 1,
            _ => {}
        }
    }

    for bucket in &mut daily {
        bucket.cache_hit_pct = nypi_core::read_model::cache_hit_pct(
            bucket.input_tokens,
            bucket.cache_read_tokens,
            bucket.cache_write_tokens,
        );
    }
    let plane = |name: &str, tally: &Tally| PlaneMetrics {
        plane: name.into(),
        calls: tally.calls,
        cost: tally.usage.cost,
        input_tokens: tally.usage.input_tokens,
        cache_read_tokens: tally.usage.cache_read_tokens,
        cache_write_tokens: tally.usage.cache_write_tokens,
        output_tokens: tally.usage.output_tokens,
        cache_hit_pct: tally.usage.cache_hit_pct(),
        avg_latency_ms: tally.average(),
        errors: tally.errors,
        timeouts: tally.timeouts,
    };
    let by_plane = vec![plane("chat", &chat), plane("principal", &principal_plane), plane("worker", &worker)];
    let mut by_model: Vec<ModelMetrics> = models
        .into_iter()
        .map(|(model, tally)| ModelMetrics {
            model,
            calls: tally.calls,
            cost: tally.usage.cost,
            input_tokens: tally.usage.input_tokens,
            cache_read_tokens: tally.usage.cache_read_tokens,
            cache_write_tokens: tally.usage.cache_write_tokens,
            output_tokens: tally.usage.output_tokens,
            cache_hit_pct: tally.usage.cache_hit_pct(),
            avg_latency_ms: tally.average(),
            errors: tally.errors,
        })
        .collect();
    by_model.sort_by(|a, b| b.cost.total_cmp(&a.cost).then(b.calls.cmp(&a.calls)).then(a.model.cmp(&b.model)));
    let mut tools: Vec<ToolMetrics> = tools
        .into_iter()
        .map(|(name, mut tally)| {
            tally.durations.sort_unstable();
            ToolMetrics {
                name,
                planes: tally.planes,
                calls: tally.calls,
                error_pct: pct(tally.errors, tally.calls),
                timeout_pct: pct(tally.timeouts, tally.calls),
                p50_ms: percentile(&tally.durations, 50.0),
                p95_ms: percentile(&tally.durations, 95.0),
                max_ms: tally.durations.last().copied().unwrap_or(0),
            }
        })
        .collect();
    tools.sort_by(|a, b| b.calls.cmp(&a.calls).then(a.name.cmp(&b.name)));
    Telemetry { days: window.count as u32, daily, by_plane, by_model, tools, reliability }
}

#[cfg(test)]
mod tests {
    use nypi_core::principal::Priority;
    use serde_json::{Value, json};

    use super::super::traces::fixture::{Home, chain, created, finished, said, settled, tool, usage};
    use super::*;

    /// The chain of `fixture::chain`, a review that sent its task back after a nudge, a
    /// compaction, and a lookup of chat's that ran out of time.
    fn home() -> Home {
        let home = Home::new();
        chain(&home, "nothing-secret");
        home.activation(
            "a-p2",
            &[
                created(&home, 150, Priority::P1, "Task settled: Run the tests", settled("t-1")),
                ActivationEvent::Started { at: home.ago(150) },
                said(&home, 148, 600, usage(10, 0, 0, 5, 0.002), &["continue_task"]),
                tool(
                    &home,
                    147,
                    "continue_task",
                    json!({ "task_id": "t-1", "critique": "show the output" }),
                    "Sent back.",
                ),
                ActivationEvent::Nudged { at: home.ago(146), text: "Dispose of it.".into() },
                finished(&home, 145, "Sent back", 0.002),
            ],
        );
        home.decision(json!({ "seq": 3, "activationId": "a-p2", "at": home.ago(145), "triggerKind": "taskSettled",
            "cost": 0.002, "inputTokens": 10, "outputTokens": 5 }));
        home.audit(&[home.record(
            140,
            "harness",
            "p-1",
            "s1",
            json!({ "compaction": { "tokensBefore": 90000, "reason": "threshold" } }),
        )]);
        // The approval reviewer let one call run and sent one to the user; the fabric finished
        // two calls, one failed (decision D111). A call's start is not a finished call.
        home.audit(&[
            home.record(139, "approval", "p-1", "s1", json!({ "stage": "guardian", "autoApproved": true })),
            home.record(139, "approval", "p-1", "s1", json!({ "stage": "guardian", "autoApproved": false })),
            home.record(139, "approval", "p-1", "s1", json!({ "decision": { "approved": true } })),
            home.record(139, "fabric", "p-1", "s1", json!({ "call": { "id": "f-1", "tool": "nypi_read" } })),
            home.record(139, "fabric", "p-1", "s1", json!({ "result": { "id": "f-1", "isError": false } })),
            home.record(139, "fabric", "p-1", "s1", json!({ "result": { "id": "f-2", "isError": true } })),
        ]);
        home.turn(json!({ "turnId": "c-6", "at": home.ago(120), "origin": "userSay", "userText": "Look at the page",
            "toolCalls": [ { "name": "web_fetch", "arguments": {}, "durationMs": 3500, "outputExcerpt": "Read timed out",
                "timedOut": true, "isError": true } ],
            "cost": 0.0002, "model": "faux/chat-1", "durationMs": 4000, "inputTokens": 5, "outputTokens": 2 }));
        home
    }

    #[test]
    fn the_planes_spending_by_day_plane_model_and_tool() {
        let home = home();
        let telemetry = build(&ReadCache::new(), &home.paths, &Settings::default(), 7, 7, home.now);
        assert_eq!((telemetry.days, telemetry.daily.len()), (7, 7));
        let today = home.now.with_timezone(&Local).date_naive().format("%Y-%m-%d").to_string();
        assert_eq!(telemetry.daily.last().unwrap().day, today, "oldest first, today last");
        let days: Vec<&str> = telemetry.daily.iter().map(|bucket| bucket.day.as_str()).collect();
        assert!(days.windows(2).all(|pair| pair[0] < pair[1]));
        let sum = |pick: fn(&DailyBucket) -> f64| telemetry.daily.iter().map(pick).sum::<f64>();
        assert!((sum(|b| b.chat_cost) - 0.0017).abs() < 1e-9);
        assert!((sum(|b| b.principal_cost) - 0.016).abs() < 1e-9);
        assert!((sum(|b| b.worker_cost) - 0.025).abs() < 1e-9);
        let turns: u32 = telemetry.daily.iter().map(|bucket| bucket.turns).sum();
        let activations: u32 = telemetry.daily.iter().map(|bucket| bucket.activations).sum();
        let done: u32 = telemetry.daily.iter().map(|bucket| bucket.tasks_done).sum();
        assert_eq!((turns, activations, done), (3, 3, 2));

        let planes: Vec<&str> = telemetry.by_plane.iter().map(|plane| plane.plane.as_str()).collect();
        assert_eq!(planes, ["chat", "principal", "worker"]);
        let [chat, principal, worker] = &telemetry.by_plane[..] else { unreachable!() };
        assert_eq!((chat.calls, chat.input_tokens, chat.cache_read_tokens), (3, 55, 150));
        assert_eq!((chat.avg_latency_ms, chat.timeouts, chat.errors), (Some(16_000 / 3), 1, 1));
        assert_eq!(chat.cache_hit_pct, Some(150.0 * 100.0 / 205.0));
        assert_eq!((principal.calls, principal.input_tokens, principal.cache_read_tokens), (3, 310, 1700));
        assert_eq!(principal.avg_latency_ms, Some((1500 + 1000 + 600) / 3));
        assert_eq!((worker.calls, worker.input_tokens, worker.cache_read_tokens), (2, 150, 300));
        assert!((worker.cost - 0.025).abs() < 1e-9);

        let models: Vec<&str> = telemetry.by_model.iter().map(|model| model.model.as_str()).collect();
        assert_eq!(models, ["faux/worker-1", "faux/principal-1", "faux/chat-1"], "the costliest first");
        assert_eq!(telemetry.by_model[1].calls, 3);

        let tool = |name: &str| telemetry.tools.iter().find(|tool| tool.name == name).unwrap();
        assert_eq!((tool("bash").planes.as_slice(), tool("bash").p50_ms), (&["worker".to_string()][..], 1200));
        assert_eq!(tool("web_fetch").timeout_pct, 100.0);
        assert_eq!(tool("web_fetch").error_pct, 100.0);
        assert_eq!(tool("start_task").planes, ["principal"]);
        assert_eq!(tool("signal_principal").max_ms, 5);

        let reliability = &telemetry.reliability;
        assert_eq!((reliability.retries, reliability.retries_recovered, reliability.recovery_pct), (1, 1, Some(100.0)));
        assert_eq!((reliability.compactions, reliability.principal_nudges), (1, 1));
        assert_eq!((reliability.reviews, reliability.review_rejections), (2, 1));
        assert_eq!((reliability.unchecked_changes, reliability.dropped), (0, 7));
        assert_eq!(
            (reliability.guardian_reviews, reliability.guardian_auto_approved, reliability.guardian_escalated),
            (2, 1, 1)
        );
        assert_eq!((reliability.fabric_calls, reliability.fabric_errors), (2, 1));
        // One day only: the same, in one bucket.
        assert_eq!(build(&ReadCache::new(), &home.paths, &Settings::default(), 1, 0, home.now).daily.len(), 1);
    }

    #[test]
    fn percentiles_take_the_nearest_rank() {
        let values: Vec<u64> = (1..=20).map(|n| n * 10).collect();
        assert_eq!((percentile(&values, 50.0), percentile(&values, 95.0)), (100, 190));
        assert_eq!((percentile(&[7], 95.0), percentile(&[], 50.0)), (7, 0));
    }

    /// The day's strip, telemetry, and `inspect_system` count what was spent one way (decision
    /// D121): the same tokens, costs, and cache hit rate, with tokens written to the cache counted
    /// against it, read through one `ReadCache` that a second look does not read again.
    #[test]
    fn the_day_telemetry_and_inspect_system_agree_on_spending() {
        use nypi_core::read_model::{Economics, Plane};
        let home = home();
        // Three days back, inside the week the strip compares the day with.
        home.turn(json!({ "turnId": "c-old", "at": home.ago(3 * 86_400), "origin": "userSay", "userText": "Old",
            "cost": 0.7, "model": "faux/chat-1", "durationMs": 1000, "inputTokens": 1, "outputTokens": 1 }));
        let reads = ReadCache::new();
        let records = reads.load_window(&home.paths.audit(), 2, "", nypi_core::read_model::audit::parse);
        let day: Vec<&Value> = records.iter().collect();
        let now = home.now.timestamp_millis();
        let week = Economics::over(&reads, &home.paths, now - 8 * 86_400_000, now - 86_400_000);
        let today = super::super::records::today_across(&reads, &home.paths, &day, &week, home.now);
        assert_eq!(today.tokens_in, 150 + 55 + 310, "uncached input of the workers, chat, and the Principal");
        assert_eq!(today.cache_read_tokens, 300 + 150 + 1700);
        assert_eq!(today.cache_write_tokens, 10 + 50);
        assert!((today.worker_cost - 0.025).abs() < 1e-9);
        assert!((today.chat_cost - 0.0017).abs() < 1e-9);
        assert!((today.principal_cost - 0.016).abs() < 1e-9);
        assert!((today.cost - (0.025 + 0.0017 + 0.016)).abs() < 1e-9);
        let prompt = (today.tokens_in + today.cache_read_tokens + today.cache_write_tokens) as f64;
        assert_eq!(today.cache_hit_pct, Some(today.cache_read_tokens as f64 * 100.0 / prompt));
        assert_eq!(today.errors, 1, "chat's lookup that failed");
        assert_eq!((today.retries, today.retries_recovered), (1, 1));
        assert!((today.cost_week_average - 0.1).abs() < 1e-9, "{}", today.cost_week_average);
        // The page's wire type says the same rate as the read model.
        let wire = nypi_board_proto::Usage {
            input_tokens: today.tokens_in,
            cache_read_tokens: today.cache_read_tokens,
            cache_write_tokens: today.cache_write_tokens,
            ..Default::default()
        };
        assert_eq!(wire.cache_hit_pct(), today.cache_hit_pct);

        // `inspect_system`'s economics over the same hours, line for line.
        let spent = Economics::over(&reads, &home.paths, now - 86_400_000, now + 1);
        let text = nypi_core::observe::spending(&reads, &home.paths, 24);
        let line = |name: &str, calls: u64, input: u64, read: u64, write: u64, output: u64, cost: f64| {
            let hit = nypi_core::read_model::cache_hit_pct(input, read, write).unwrap_or(0.0);
            format!(
                "- {name}: {calls} call(s), {} in ({read} cached, {hit:.0}% from cache, {write} written), {output} out, ${cost:.4}",
                input + read + write
            )
        };
        let all = line(
            "All planes",
            spent.total.calls,
            today.tokens_in,
            today.cache_read_tokens,
            today.cache_write_tokens,
            today.tokens_out,
            today.cost,
        );
        assert!(text.contains(&all), "{all}\n{text}");

        // Telemetry's planes, over its own days, which hold all of the fixture's hours.
        let telemetry = build(&reads, &home.paths, &Settings::default(), 2, 0, home.now);
        for metrics in &telemetry.by_plane {
            let plane = Plane::ALL.into_iter().find(|plane| plane.name() == metrics.plane).unwrap();
            let usage = spent.plane(plane).usage;
            assert_eq!(
                (metrics.input_tokens, metrics.cache_read_tokens, metrics.cache_write_tokens, metrics.output_tokens),
                (usage.input_tokens, usage.cache_read_tokens, usage.cache_write_tokens, usage.output_tokens),
                "{}",
                metrics.plane
            );
            assert!((metrics.cost - usage.cost).abs() < 1e-12, "{}", metrics.plane);
            assert_eq!(metrics.cache_hit_pct, usage.cache_hit_pct(), "{}", metrics.plane);
            assert!(text.contains(&line(
                plane.title(),
                spent.plane(plane).calls,
                usage.input_tokens,
                usage.cache_read_tokens,
                usage.cache_write_tokens,
                usage.output_tokens,
                usage.cost
            )));
        }
        let worker = &telemetry.by_plane[2];
        assert!((worker.cost - today.worker_cost).abs() < 1e-12);

        // A second look at the same files reads nothing of the audit log again.
        let before = reads.stats().audit_bytes_read;
        super::super::records::today_across(&reads, &home.paths, &day, &week, home.now);
        nypi_core::observe::spending(&reads, &home.paths, 24);
        build(&reads, &home.paths, &Settings::default(), 2, 0, home.now);
        assert_eq!(reads.stats().audit_bytes_read, before, "the audit log was read again");
    }
}
