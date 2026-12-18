use super::*;

/// The final JSON of `claude -p --output-format json`, shaped like Claude Code 2.1 writes it,
/// with placeholder numbers.
fn json(model: &str, is_error: bool, result: &str) -> String {
    serde_json::json!({
        "type": "result",
        "subtype": if is_error { "error_during_execution" } else { "success" },
        "is_error": is_error,
        "duration_ms": 61000,
        "num_turns": 14,
        "result": result,
        "total_cost_usd": 0.2104,
        "usage": {
            "input_tokens": 1, "output_tokens": 2,
            "cache_read_input_tokens": 3, "cache_creation_input_tokens": 4
        },
        "modelUsage": {
            model: {
                "inputTokens": 9000, "outputTokens": 6000,
                "cacheReadInputTokens": 395000, "cacheCreationInputTokens": 0,
                "costUSD": 0.2
            },
            "claude-haiku-5-5": {
                "inputTokens": 100, "outputTokens": 10,
                "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0,
                "costUSD": 0.0104
            }
        }
    })
    .to_string()
}

#[test]
fn the_final_json_gives_the_model_used_the_tokens_turns_and_cost() {
    let r = parse_report(&json("claude-sonnet-5-5", false, "done")).unwrap();
    // The model that wrote the most is the one that did the work; a small background model
    // does not count as the model of the run.
    assert_eq!(r.model, "claude-sonnet-5-5");
    assert!(!r.is_error);
    assert_eq!((r.turns, r.duration_ms), (14, 61000));
    assert_eq!(r.result, "done");
    assert!((r.cost_usd - 0.2104).abs() < 1e-9);
    // Tokens are summed over every model of the run.
    assert_eq!(
        r.usage,
        Usage {
            input: 9100,
            output: 6010,
            cache_read: 395000,
            cache_write: 0
        }
    );
}

#[test]
fn a_line_of_noise_before_the_result_is_skipped_and_garbage_is_an_error() {
    let text = format!(
        "warning: something\n{}\n",
        json("claude-haiku-5-5", false, "ok")
    );
    assert_eq!(parse_report(&text).unwrap().model, "claude-haiku-5-5");
    assert!(parse_report("not json").is_err());
    assert!(parse_report("{\"type\":\"assistant\"}").is_err());
    assert!(parse_report("").is_err());
}

#[test]
fn without_model_usage_the_top_level_usage_counts_and_the_model_is_unknown() {
    let text = r#"{"type":"result","is_error":false,"num_turns":1,"result":"x","total_cost_usd":0.01,
        "usage":{"input_tokens":5,"output_tokens":6,"cache_read_input_tokens":7,"cache_creation_input_tokens":8}}"#;
    let r = parse_report(text).unwrap();
    assert_eq!(r.model, "");
    assert_eq!(r.usage.total(), 26);
}

#[test]
fn an_alias_matches_its_family_and_a_full_name_matches_itself() {
    for (configured, actual, ok) in [
        ("haiku", "claude-haiku-5-5", true),
        ("haiku", "claude-sonnet-5-5", false),
        ("sonnet", "claude-sonnet-5-5", true),
        ("claude-haiku-5-5", "claude-haiku-5-5", true),
        ("claude-haiku-5-5", "claude-haiku-5-5-20261001", true),
        ("claude-haiku-5-5", "claude-haiku-4-5", false),
        ("haiku", "", false),
        ("", "claude-haiku-5-5", false),
    ] {
        assert_eq!(
            model_matches(configured, actual),
            ok,
            "{configured} {actual}"
        );
    }
}

#[test]
fn a_usage_limit_is_read_with_its_reset_time_or_without_one() {
    let limited = |text: &str| ModelReport {
        is_error: true,
        result: text.into(),
        ..ModelReport::default()
    };
    for (text, want) in [
        (
            "Claude AI usage limit reached|1800003600",
            Some(Limit::Until(1_800_003_600)),
        ),
        (
            "You've hit your limit · resets 3pm (Europe/Belgrade)",
            Some(Limit::Unknown),
        ),
        (
            "API Error: 429 {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\"}}",
            Some(Limit::Unknown),
        ),
        ("5-hour limit reached ∙ resets 3am", Some(Limit::Unknown)),
        ("Error: the tool failed", None),
    ] {
        assert_eq!(limit_of(&limited(text)), want, "{text}");
    }
    // A successful run that merely talks about limits is no limit.
    let ok = ModelReport {
        result: "usage limit reached".into(),
        ..ModelReport::default()
    };
    assert_eq!(limit_of(&ok), None);
}

#[test]
fn the_usage_line_is_short_and_says_the_price_is_the_list_price() {
    let r = ModelReport {
        model: "claude-haiku-5-5".into(),
        turns: 14,
        cost_usd: 0.2104,
        usage: Usage {
            input: 9000,
            output: 6000,
            cache_read: 395000,
            cache_write: 0,
        },
        ..ModelReport::default()
    };
    assert_eq!(
        usage_line(&r),
        "claude-haiku-5-5 · 14 turns · 410k tokens (395k from cache) · $0.21 at list price"
    );
    let one = ModelReport {
        model: "m".into(),
        turns: 1,
        usage: Usage {
            input: 950,
            ..Usage::default()
        },
        ..ModelReport::default()
    };
    assert_eq!(
        usage_line(&one),
        "m · 1 turn · 950 tokens (0 from cache) · $0.00 at list price"
    );
    assert_eq!(short_tokens(1_250_000), "1.2M");
}

#[test]
fn the_estimate_is_a_range_for_known_families_and_none_for_others() {
    let (low, high) = estimate("haiku", 20).unwrap();
    assert!(low > 0.0 && low < high, "{low} {high}");
    let (_, sonnet) = estimate("claude-sonnet-5-5", 20).unwrap();
    assert!(sonnet > high);
    // More turns, more money.
    assert!(estimate("haiku", 40).unwrap().1 > high);
    assert_eq!(estimate("some-other-model", 20), None);
}

/// A real result of `claude -p --output-format json` (Claude Code 2.1.322) whose login had
/// expired, with its ids replaced: an error with `subtype` "success", one turn, no
/// `modelUsage`, nothing spent.
#[test]
fn a_real_failed_result_is_read_as_an_error_with_no_model_and_no_cost() {
    let r = parse_report(include_str!("testdata/claude_result_auth_error.json")).unwrap();
    assert!(r.is_error);
    assert_eq!(r.subtype, "success");
    assert_eq!((r.model.as_str(), r.turns, r.cost_usd), ("", 1, 0.0));
    assert_eq!(r.usage.total(), 0);
    assert!(
        r.result.starts_with("Failed to authenticate"),
        "{}",
        r.result
    );
    assert_eq!(limit_of(&r), None);
}

#[test]
fn an_authentication_failure_is_told_from_other_errors() {
    let real = parse_report(include_str!("testdata/claude_result_auth_error.json")).unwrap();
    assert!(auth_failure(&real));
    let error = |text: &str| ModelReport {
        is_error: true,
        result: text.into(),
        ..Default::default()
    };
    for (text, auth) in [
        ("Failed to authenticate: OAuth session expired", true),
        ("Invalid API key · Please run /login", true),
        ("API Error: 401 {\"type\":\"authentication_error\"}", true),
        ("OAuth token has expired", true),
        ("Please run /login", true),
        ("API Error: 500 internal server error", false),
        ("Claude AI usage limit reached|1800007200", false),
        ("error_max_turns", false),
        ("", false),
    ] {
        assert_eq!(auth_failure(&error(text)), auth, "{text}");
    }
    // Only an error: an answer that talks about logins is not one.
    let fine = ModelReport {
        result: "Failed to authenticate is a string in the diff".into(),
        ..Default::default()
    };
    assert!(!auth_failure(&fine));
}

/// Real results of `claude -p --output-format json --model haiku` (Claude Code 2.1.322), ids
/// replaced: a conflict resolved in three turns, and one the model declined in two.
#[test]
fn real_successful_results_are_read_with_the_full_model_id_and_their_cost() {
    let ok = parse_report(include_str!("testdata/claude_result_ok.json")).unwrap();
    assert!(!ok.is_error);
    assert_eq!(ok.subtype, "success");
    assert_eq!(ok.model, "claude-haiku-5-5");
    assert!(model_matches("haiku", &ok.model));
    assert!(!model_matches("sonnet", &ok.model));
    assert_eq!((ok.turns, ok.cost_usd), (3, 0.0012344));
    assert_eq!(
        ok.usage,
        Usage {
            input: 6,
            output: 613,
            cache_read: 17770,
            cache_write: 3748,
        }
    );
    assert!(ok.api_ms > 0);
    assert!(ok.result.ends_with("LINEWORKER: RESOLVED"), "{}", ok.result);
    assert!(!auth_failure(&ok));
    let declined = parse_report(include_str!("testdata/claude_result_unresolved.json")).unwrap();
    assert_eq!(
        (declined.model.as_str(), declined.turns),
        ("claude-haiku-5-5", 2)
    );
    assert!(declined.result.contains("LINEWORKER: UNRESOLVED"));
}

/// The real costs follow the price table: input, output and cache reads at [`PRICES`], cache
/// writes (Claude Code writes a one-hour cache) at twice the input price.
#[test]
fn the_haiku_prices_reproduce_the_real_costs() {
    let p = price("claude-haiku-5-5").unwrap();
    for fixture in [
        include_str!("testdata/claude_result_ok.json"),
        include_str!("testdata/claude_result_unresolved.json"),
    ] {
        let r = parse_report(fixture).unwrap();
        let u = r.usage;
        let cost = (u.input as f64 * p.input
            + u.output as f64 * p.output
            + u.cache_read as f64 * p.cache_read
            + u.cache_write as f64 * p.input * 2.0)
            / 1e6;
        assert!((cost - r.cost_usd).abs() < 1e-9, "{cost} vs {}", r.cost_usd);
    }
}

#[test]
fn an_authentication_failure_needs_a_run_that_reached_no_model() {
    for fixture in [
        include_str!("testdata/claude_result_auth_error.json"),
        include_str!("testdata/claude_result_not_logged_in.json"),
    ] {
        let r = parse_report(fixture).unwrap();
        assert_eq!((r.api_ms, r.usage.total(), r.model.as_str()), (0, 0, ""));
        assert!(auth_failure(&r), "{}", r.result);
    }
    // A run that took turns and used tokens, whose error text echoes a login phrase (text from
    // the pull request, say), is not a configuration problem.
    let mut echoed = parse_report(include_str!("testdata/claude_result_ok.json")).unwrap();
    for text in [
        "Failed to authenticate: OAuth session expired",
        "Invalid API key · Please run /login",
        "API Error: 401 authentication_error",
    ] {
        echoed.is_error = true;
        echoed.result = text.into();
        assert!(!auth_failure(&echoed), "{text}");
        let mut no_tokens = echoed.clone();
        no_tokens.usage = Usage::default();
        no_tokens.model.clear();
        assert!(!auth_failure(&no_tokens), "api time alone: {text}");
        no_tokens.api_ms = 0;
        assert!(auth_failure(&no_tokens), "{text}");
    }
}

#[test]
fn usage_and_cost_are_read_when_present_and_zero_when_missing_or_malformed() {
    let base = |extra: serde_json::Value| {
        let mut v = serde_json::json!({"type": "result", "is_error": false, "result": "ok"});
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        v.to_string()
    };
    let full = Usage {
        input: 1,
        output: 2,
        cache_read: 3,
        cache_write: 4,
    };
    let cases = [
        (
            "usage and cost present",
            base(serde_json::json!({
                "total_cost_usd": 0.5,
                "usage": {"input_tokens": 1, "output_tokens": 2,
                          "cache_read_input_tokens": 3, "cache_creation_input_tokens": 4}
            })),
            full.clone(),
            0.5,
        ),
        (
            "usage missing",
            base(serde_json::json!({"total_cost_usd": 0.5})),
            Usage::default(),
            0.5,
        ),
        (
            "usage malformed",
            base(serde_json::json!({
                "total_cost_usd": 0.5,
                "usage": {"input_tokens": "many", "output_tokens": -2}
            })),
            Usage::default(),
            0.5,
        ),
        (
            "usage not an object",
            base(serde_json::json!({"usage": "none", "modelUsage": []})),
            Usage::default(),
            0.0,
        ),
        (
            "cost missing",
            base(serde_json::json!({
                "usage": {"input_tokens": 1, "output_tokens": 2,
                          "cache_read_input_tokens": 3, "cache_creation_input_tokens": 4}
            })),
            full,
            0.0,
        ),
    ];
    for (name, text, usage, cost) in cases {
        let r = parse_report(&text).unwrap();
        assert_eq!(r.usage, usage, "{name}");
        assert!((r.cost_usd - cost).abs() < 1e-9, "{name}");
    }
}
