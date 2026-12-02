use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use lineworker::decide::Config;
use lineworker::forge::Forge;
use lineworker::gitea::Gitea;
use lineworker::github::GitHub;

const USAGE: &str = "usage: lineworker scan (--github | --gitea) OWNER/REPO
       lineworker [--version | --help]

scan    What lineworker would do about each open pull request of a repository: which are
        stuck, why and for how long, and what it would do. It changes nothing.
        The token is read from GITHUB_TOKEN or GH_TOKEN; without one only public
        repositories can be read (60 requests an hour). GITHUB_API_URL sets another API.
        With --gitea the server is GITEA_URL (for example https://gitea.example.com) and the
        token GITEA_TOKEN.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["--version" | "-V"] => {
            println!("lineworker {}", lineworker::version());
            ExitCode::SUCCESS
        }
        [] | ["--help" | "-h"] => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        ["scan", "--github", repo] => scan(repo, github()),
        ["scan", "--gitea", repo] => match gitea() {
            Ok(forge) => scan(repo, forge),
            Err(e) => {
                eprintln!("lineworker: {e}");
                ExitCode::from(2)
            }
        },
        _ => {
            eprintln!("lineworker: unknown arguments {args:?}\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn github() -> Box<dyn Forge> {
    let token = std::env::var("GITHUB_TOKEN")
        .ok()
        .or_else(|| std::env::var("GH_TOKEN").ok());
    let api = std::env::var("GITHUB_API_URL").ok();
    Box::new(GitHub::new(api.as_deref(), token))
}

fn gitea() -> Result<Box<dyn Forge>, String> {
    let url = std::env::var("GITEA_URL").map_err(|_| "--gitea needs GITEA_URL".to_string())?;
    Ok(Box::new(Gitea::new(
        &url,
        std::env::var("GITEA_TOKEN").ok(),
    )))
}

fn scan(repo: &str, forge: Box<dyn Forge>) -> ExitCode {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    match lineworker::scan::run(forge.as_ref(), repo, now, &Config::default()) {
        Ok(report) => {
            print!("{report}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("lineworker: {e}");
            ExitCode::FAILURE
        }
    }
}
