#![no_main]
//! The end of a check's log is outside input: matching it against the patterns must not panic.
use libfuzzer_sys::fuzz_target;
use lineworker::infra::InfraRules;

fuzz_target!(|input: (Vec<String>, String)| {
    let (patterns, log) = input;
    let rules = InfraRules {
        log_patterns: patterns,
        ..InfraRules::default()
    };
    let _ = rules.names(&log);
    // Patterns with `*` are matched against names too.
    for p in &rules.log_patterns {
        let _ = lineworker::mainline::glob(p, &log);
    }
});
