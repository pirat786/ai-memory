use crate::{checks::local_dir, tokens};
use aimem_core::{
    db::data_dir,
    project::detect_project,
    semantic,
    telemetry::{self, CommandRun, StatsFilter, StatsReport},
};
use chrono::{Duration, Utc};
use clap::Args;
use std::{cell::RefCell, fs, path::PathBuf};

#[derive(Args, Debug)]
pub struct StatsArgs {
    /// Show statistics for today (UTC)
    #[arg(long)]
    pub today: bool,
    /// Show statistics for the last N days
    #[arg(long, conflicts_with = "today")]
    pub days: Option<u32>,
    /// Filter by project ID
    #[arg(long)]
    pub project: Option<String>,
    /// Detect project filter from this directory
    #[arg(long, conflicts_with = "project")]
    pub cwd: Option<PathBuf>,
    /// Output report as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Default)]
struct RunAccumulator {
    active: bool,
    record: bool,
    command: String,
    project_id: String,
    input_bytes: u64,
    input_tokens: u64,
    input_exact: bool,
    output_bytes: u64,
    output_tokens: u64,
    output_exact: bool,
    has_output: bool,
    result_count: Option<u64>,
}

thread_local! {
    static ACTIVE_RUN: RefCell<RunAccumulator> = RefCell::new(RunAccumulator::default());
}

pub fn begin_run(command: &str, input: &str, project_id: Option<String>, record: bool) {
    let (in_tok, in_exact) = tokens::measure(input);
    ACTIVE_RUN.with(|cell| {
        *cell.borrow_mut() = RunAccumulator {
            active: true,
            record,
            command: command.to_string(),
            project_id: project_id.unwrap_or_default(),
            input_bytes: input.len() as u64,
            input_tokens: in_tok as u64,
            input_exact: in_exact,
            output_bytes: 0,
            output_tokens: 0,
            output_exact: true,
            has_output: false,
            result_count: None,
        };
    });
}

pub fn set_project(project_id: &str) {
    ACTIVE_RUN.with(|cell| {
        let mut acc = cell.borrow_mut();
        if acc.active && acc.project_id.is_empty() {
            acc.project_id = project_id.to_string();
        }
    });
}

pub fn record_input(text: &str) {
    if text.is_empty() {
        return;
    }
    let (tok, exact) = tokens::measure(text);
    ACTIVE_RUN.with(|cell| {
        let mut acc = cell.borrow_mut();
        if acc.active {
            acc.input_bytes += text.len() as u64;
            acc.input_tokens += tok as u64;
            acc.input_exact = acc.input_exact && exact;
        }
    });
}

pub fn record_output(text: &str) {
    let (tok, exact) = tokens::measure(text);
    ACTIVE_RUN.with(|cell| {
        let mut acc = cell.borrow_mut();
        if acc.active {
            acc.output_bytes += text.len() as u64;
            acc.output_tokens += tok as u64;
            acc.output_exact = if acc.has_output {
                acc.output_exact && exact
            } else {
                exact
            };
            acc.has_output = true;
        }
    });
}

pub fn record_results(count: usize) {
    ACTIVE_RUN.with(|cell| {
        let mut acc = cell.borrow_mut();
        if acc.active {
            acc.result_count = Some(count as u64);
        }
    });
}

pub fn emit_stdout(text: &str) {
    record_output(text);
    print!("{text}");
}

pub fn finish_run(exit_code: i32, elapsed_ms: u64) {
    let acc = ACTIVE_RUN.with(|cell| std::mem::take(&mut *cell.borrow_mut()));
    let cache = telemetry::take_cache_snapshot();
    if !acc.active || !acc.record || telemetry::is_disabled() {
        return;
    }
    let tokens_exact = if acc.has_output {
        acc.output_exact && (acc.input_bytes == 0 || acc.input_exact)
    } else {
        acc.input_exact
    };
    let run = CommandRun {
        ts: Utc::now().to_rfc3339(),
        command: acc.command,
        project_id: acc.project_id,
        duration_ms: elapsed_ms,
        input_bytes: acc.input_bytes,
        output_bytes: acc.output_bytes,
        input_tokens: acc.input_tokens,
        output_tokens: acc.output_tokens,
        tokens_exact,
        cache_hits: cache.hits,
        cache_misses: cache.misses,
        cache_detail: cache.detail,
        result_count: acc.result_count,
        exit_code,
        model_mode: semantic::model_mode().to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    };
    let _ = telemetry::record_run(&run);
}

fn load_feedback_votes(project_id: Option<&str>) -> (u64, u64) {
    let mut helpful = 0u64;
    let mut unhelpful = 0u64;
    let files: Vec<PathBuf> = if let Some(pid) = project_id {
        vec![local_dir(pid).join("feedback.jsonl")]
    } else {
        let reports_dir = data_dir().join("reports");
        let Ok(entries) = fs::read_dir(reports_dir) else {
            return (0, 0);
        };
        entries
            .filter_map(|e| e.ok())
            .map(|e| e.path().join("feedback.jsonl"))
            .collect()
    };
    for path in files {
        let Ok(content) = fs::read_to_string(path) else {
            continue;
        };
        for line in content.lines() {
            if let Ok((_id, _agent, is_helpful)) =
                serde_json::from_str::<(String, String, bool)>(line)
            {
                if is_helpful {
                    helpful += 1;
                } else {
                    unhelpful += 1;
                }
            }
        }
    }
    (helpful, unhelpful)
}

fn fmt_pct(rate: Option<f64>) -> String {
    match rate {
        Some(v) => format!("{:.1}%", v * 100.0),
        None => "-".into(),
    }
}

fn print_report(report: &StatsReport) {
    let scope = report.project_id.as_deref().unwrap_or("all projects");
    println!("AI Memory Stats ({}, {scope})", report.window);
    if report.total_calls == 0 {
        println!("No recorded calls in this window.");
        if report.usefulness.helpful_votes > 0 || report.usefulness.unhelpful_votes > 0 {
            println!(
                "Feedback votes: {} helpful / {} unhelpful ({})",
                report.usefulness.helpful_votes,
                report.usefulness.unhelpful_votes,
                fmt_pct(report.usefulness.helpful_rate)
            );
        }
        return;
    }
    println!(
        "Calls: {} | Errors: {} ({}) | Tokens: in {} / out {} ({} exact calls) | Cache hit: {}",
        report.total_calls,
        report.error_calls,
        fmt_pct(report.error_rate),
        report.total_input_tokens,
        report.total_output_tokens,
        report.exact_token_calls,
        fmt_pct(report.cache_hit_rate),
    );
    println!();
    println!(
        "{:<18} {:>6} {:>7} {:>7} {:>7} {:>9} {:>8} {:>8}",
        "Command", "Calls", "Avg ms", "P50 ms", "P95 ms", "Avg OutT", "Cache%", "Empty%"
    );
    for c in &report.commands {
        println!(
            "{:<18} {:>6} {:>7.1} {:>7} {:>7} {:>9.1} {:>8} {:>8}",
            c.command,
            c.calls,
            c.avg_ms,
            c.p50_ms,
            c.p95_ms,
            c.avg_output_tokens,
            fmt_pct(c.cache_hit_rate),
            fmt_pct(c.empty_result_rate),
        );
    }
    if !report.cache_by_kind.is_empty() {
        println!();
        print!("Cache:");
        for k in &report.cache_by_kind {
            print!(
                " {} {}/{} ({})",
                k.kind,
                k.hits,
                k.hits + k.misses,
                fmt_pct(k.hit_rate)
            );
        }
        println!();
    }
    println!(
        "Usefulness: non-empty queries {} ({} measured) | feedback {} helpful / {} unhelpful ({})",
        fmt_pct(report.usefulness.non_empty_query_rate),
        report.usefulness.queries_measured,
        report.usefulness.helpful_votes,
        report.usefulness.unhelpful_votes,
        fmt_pct(report.usefulness.helpful_rate),
    );
}

pub fn run(args: StatsArgs) -> Result<(), String> {
    let (since_rfc3339, window_label) = if args.today {
        let today = Utc::now().date_naive().format("%Y-%m-%d").to_string();
        (Some(format!("{today}T00:00:00+00:00")), "today".to_string())
    } else if let Some(days) = args.days {
        let cutoff = (Utc::now() - Duration::days(i64::from(days))).to_rfc3339();
        (Some(cutoff), format!("last {days}d"))
    } else {
        (None, "all".to_string())
    };
    let project_id = if let Some(pid) = args.project {
        Some(pid)
    } else {
        args.cwd.as_deref().map(|dir| detect_project(Some(dir)).id)
    };
    let filter = StatsFilter {
        since_rfc3339,
        project_id: project_id.clone(),
        window_label,
    };
    let mut report = telemetry::query_stats(&filter).map_err(|e| e.to_string())?;
    let (helpful, unhelpful) = load_feedback_votes(project_id.as_deref());
    report.usefulness.helpful_votes = helpful;
    report.usefulness.unhelpful_votes = unhelpful;
    report.usefulness.helpful_rate =
        (helpful + unhelpful > 0).then(|| helpful as f64 / (helpful + unhelpful) as f64);

    if args.json {
        println!(
            "{}",
            serde_json::to_string(&report).map_err(|e| e.to_string())?
        );
    } else {
        print_report(&report);
    }
    Ok(())
}
