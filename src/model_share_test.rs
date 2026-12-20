use super::*;

fn w(utilization: f64, resets_at: Time) -> Option<Window> {
    Some(Window {
        utilization,
        resets_at,
    })
}

fn usage(five: Option<Window>, week: Option<Window>) -> Result<Windows, String> {
    Ok(Windows {
        five_hour: five,
        week,
    })
}

const FIVE: Option<Share> = Some(Share(800_000));
const WEEK: Option<Share> = Some(Share(900_000));

#[test]
fn a_run_starts_below_every_configured_share() {
    let u = usage(w(0.39, 100), w(0.49, 200));
    assert_eq!(may_start(&u, (FIVE, WEEK)), Ok(()));
    assert_eq!(may_start(&u, (None, None)), Ok(()));
}

#[test]
fn a_window_at_or_above_its_share_holds_the_run_until_its_reset() {
    let at = usage(w(0.8, 100), w(0.1, 200));
    assert_eq!(
        may_start(&at, (FIVE, WEEK)),
        Err(Wait::Until {
            window: "five-hour",
            until: 100
        })
    );
    let week = usage(w(0.1, 100), w(0.95, 200));
    assert_eq!(
        may_start(&week, (FIVE, WEEK)),
        Err(Wait::Until {
            window: "weekly",
            until: 200
        })
    );
}

#[test]
fn two_full_windows_wait_for_the_later_reset() {
    let u = usage(w(0.9, 100), w(0.95, 200));
    assert_eq!(
        may_start(&u, (FIVE, WEEK)),
        Err(Wait::Until {
            window: "weekly",
            until: 200
        })
    );
}

#[test]
fn a_window_without_a_share_is_not_looked_at() {
    let u = usage(w(0.99, 100), None);
    assert_eq!(may_start(&u, (None, None)), Ok(()));
    assert_eq!(
        may_start(&u, (None, Some(Share(1_000_000)))),
        Err(Wait::Unknown("the weekly window was not reported".into()))
    );
    assert_eq!(may_start(&usage(w(0.1, 1), None), (FIVE, None)), Ok(()));
}

#[test]
fn unknown_usage_holds_the_run_when_a_share_is_set() {
    let bad: Result<Windows, String> = Err("no reading".into());
    assert_eq!(
        may_start(&bad, (FIVE, None)),
        Err(Wait::Unknown("no reading".into()))
    );
    assert_eq!(may_start(&bad, (None, None)), Ok(()));
    assert!(matches!(
        may_start(&usage(None, w(0.1, 1)), (FIVE, None)),
        Err(Wait::Unknown(_))
    ));
}

const STREAM: &str = include_str!("testdata/claude_stream_rate_limit.jsonl");

#[test]
fn the_windows_are_read_from_the_rate_limit_event_of_a_real_run() {
    let u = parse_windows(STREAM).unwrap();
    assert_eq!(u.five_hour, w(0.39, 1797759000));
    assert_eq!(u.week, w(0.49, 1798156800));
}

#[test]
fn the_last_event_wins_and_an_output_without_one_is_an_error() {
    let two = format!(
        "{}\n{}\n",
        STREAM
            .lines()
            .find(|l| l.contains("rate_limit_event"))
            .unwrap(),
        r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","unifiedWindows":{"five_hour":{"utilization":0.7,"resetsAt":5}}}}"#
    );
    let u = parse_windows(&two).unwrap();
    assert_eq!(u.five_hour, w(0.7, 5));
    assert_eq!(u.week, None);
    assert!(parse_windows("{\"type\":\"result\"}\nnot json\n").is_err());
    let none = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed"}}"#;
    assert!(parse_windows(none).is_err());
}
