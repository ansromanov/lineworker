use super::*;

#[test]
fn flags_are_parsed_and_unknown_ones_refused() {
    let f = Flags::parse(&[
        "--apply",
        "--interval",
        "2m",
        "--listen",
        "0.0.0.0:1",
        "--allow-remote",
    ])
    .unwrap();
    assert_eq!(
        f,
        Flags {
            apply: true,
            allow_remote: true,
            interval: Some("2m".into()),
            listen: Some("0.0.0.0:1".into()),
            metrics_file: None
        }
    );
    assert_eq!(Flags::parse(&[]).unwrap(), Flags::default());
    assert!(
        Flags::parse(&["--interval"])
            .unwrap_err()
            .contains("needs a value")
    );
    assert!(Flags::parse(&["--nope"]).unwrap_err().contains("unknown"));
}

#[test]
fn an_interval_is_seconds_minutes_or_hours_and_not_too_short() {
    assert_eq!(parse_interval("90s").unwrap(), Duration::from_secs(90));
    assert_eq!(parse_interval("5m").unwrap(), Duration::from_secs(300));
    assert_eq!(parse_interval("2h").unwrap(), Duration::from_secs(7200));
    assert_eq!(parse_interval("30").unwrap(), Duration::from_secs(30));
    for bad in ["", "m", "5x", "1.5m", "-5m", "5s"] {
        assert!(parse_interval(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn only_a_loopback_address_is_allowed_without_the_remote_flag() {
    assert!(check_listen("127.0.0.1:9464", false).is_ok());
    assert!(check_listen("[::1]:9464", false).is_ok());
    let err = check_listen("0.0.0.0:9464", false).unwrap_err();
    assert!(err.contains("--allow-remote"), "{err}");
    assert!(check_listen("0.0.0.0:9464", true).is_ok());
    assert!(check_listen("not an address", true).is_err());
}

#[test]
fn health_is_ok_until_the_passes_stop_for_three_intervals() {
    let i = Duration::from_secs(300);
    assert_eq!(health(0, 5000, i).status, 200);
    assert_eq!(health(1000, 1000 + 900, i).status, 200);
    let late = health(1000, 1000 + 901, i);
    assert_eq!(late.status, 503);
    assert!(late.body.contains("901 s ago"));
}

#[test]
fn the_routes_serve_metrics_health_and_a_page() {
    crate::metrics::build_info("test", "serve");
    let m = route("/metrics", 0, Duration::from_secs(60));
    assert!(m.content_type.contains("version=0.0.4"));
    assert!(
        m.body
            .contains("lineworker_build_info{mode=\"serve\",version=\"test\"} 1")
    );
    assert_eq!(route("/healthz", 0, Duration::from_secs(60)).status, 200);
    assert!(
        route("/", 0, Duration::from_secs(60))
            .body
            .contains("/metrics")
    );
    assert_eq!(route("/digest", 0, Duration::from_secs(60)).status, 200);
    assert_eq!(route("/x", 0, Duration::from_secs(60)).status, 404);
}

#[test]
fn the_metrics_file_is_written_whole_through_a_temporary_file() {
    let dir = std::env::temp_dir().join(format!("lineworker-metrics-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("lineworker.prom");
    let path = path.to_str().unwrap();
    write_metrics_file(path, "a 1\n").unwrap();
    write_metrics_file(path, "a 2\n").unwrap();
    assert_eq!(std::fs::read_to_string(path).unwrap(), "a 2\n");
    assert!(!std::path::Path::new(&format!("{path}.tmp")).exists());
    std::fs::remove_dir_all(&dir).unwrap();
}
