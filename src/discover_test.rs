use super::*;
use std::collections::HashMap;

fn found(name: &str) -> Found {
    Found {
        name: name.into(),
        archived: false,
        fork: false,
        mirror: false,
    }
}

fn section(toml: &str) -> ForgeSection {
    File::parse(&format!(
        "[[forge]]\nname = \"f\"\nkind = \"github\"\n{toml}"
    ))
    .unwrap()
    .forges
    .remove(0)
}

#[test]
fn archived_forks_and_mirrors_are_skipped_unless_asked_for() {
    let mut a = found("o/archived");
    a.archived = true;
    let mut f = found("o/fork");
    f.fork = true;
    let mut m = found("o/mirror");
    m.mirror = true;
    let all = [found("o/plain"), a, f, m];
    assert_eq!(select(&all, &section("owners = [\"o\"]")), vec!["o/plain"]);
    let all_on = section(
        "owners = [\"o\"]\ninclude_archived = true\ninclude_forks = true\ninclude_mirrors = true",
    );
    assert_eq!(select(&all, &all_on).len(), 4);
}

#[test]
fn include_and_exclude_patterns_narrow_the_list_without_case() {
    let all = [
        found("O/cwa-one"),
        found("O/cwa-two"),
        found("O/other"),
        found("O/cwa-skip"),
    ];
    let s = section("owners = [\"O\"]\ninclude = [\"o/CWA-*\"]\nexclude = [\"*-skip\"]");
    assert_eq!(select(&all, &s), vec!["O/cwa-one", "O/cwa-two"]);
    let only_exclude = section("owners = [\"O\"]\nexclude = [\"O/other\"]");
    assert_eq!(select(&all, &only_exclude).len(), 3);
}

struct Fake(HashMap<&'static str, Result<Vec<Found>, String>>);

impl Lister for Fake {
    fn installed(&self) -> Result<Vec<Found>, String> {
        self.0
            .get("*installed")
            .cloned()
            .unwrap_or_else(|| Err("none".into()))
    }
    fn repositories(&self, owner: &str) -> Result<Vec<Found>, String> {
        self.0
            .get(owner)
            .cloned()
            .unwrap_or_else(|| Err("no such owner".into()))
    }
}

#[test]
fn what_the_file_names_comes_first_and_every_repository_is_served_once() {
    let file = File::parse(
        r#"
        [[forge]]
        name = "org"
        kind = "github"
        owners = ["acme", "broken", "bob"]
        exclude = ["acme/legacy"]

        [[repository]]
        name = "Acme/Shop"
        merge_method = "merge"
        [[repository]]
        name = "acme/*"
        quiet_secs = 1800
        "#,
    )
    .unwrap();
    let mut owners = HashMap::new();
    owners.insert(
        "acme",
        Ok(vec![
            found("acme/shop"),
            found("acme/api"),
            found("acme/legacy"),
        ]),
    );
    owners.insert("broken", Err("HTTP 500".to_string()));
    owners.insert("bob", Ok(vec![found("bob/tool")]));
    let lister = |_: &ForgeSection| Ok(Box::new(Fake(owners.clone())) as Box<dyn Lister>);
    let (targets, errors) = targets(&file, &lister);
    let names: Vec<_> = targets
        .iter()
        .map(|t| (t.name.as_str(), t.forge.as_str()))
        .collect();
    // The named repository keeps its own forge and spelling; the pattern is no repository.
    assert_eq!(
        names,
        vec![
            ("Acme/Shop", "github"),
            ("acme/api", "org"),
            ("bob/tool", "org")
        ]
    );
    assert_eq!(errors.len(), 1);
    assert!(
        errors[0].contains("broken") && errors[0].contains("HTTP 500"),
        "{errors:?}"
    );
}

#[test]
fn a_forge_that_cannot_be_reached_is_one_error_and_the_rest_is_still_served() {
    let file = File::parse(
        "[[forge]]\nname = \"down\"\nkind = \"gitea\"\nowners = [\"a\"]\n[[repository]]\nname = \"x/y\"\n",
    )
    .unwrap();
    let lister = |_: &ForgeSection| Err::<Box<dyn Lister>, _>("no token".to_string());
    let (targets, errors) = targets(&file, &lister);
    assert_eq!(targets.len(), 1);
    assert!(errors[0].contains("down") && errors[0].contains("no token"));
}

#[test]
fn a_forge_with_an_app_serves_what_the_app_is_installed_on() {
    let file = File::parse(
        "[[forge]]\nname = \"app\"\nkind = \"github\"\ndiscover = \"installations\"\nexclude = [\"a/skip\"]\n\
         [forge.app]\napp_id = 1\nprivate_key_file = \"k.pem\"\n",
    )
    .unwrap();
    let mut owners = HashMap::new();
    let mut archived = found("a/old");
    archived.archived = true;
    owners.insert(
        "*installed",
        Ok(vec![found("a/one"), found("a/skip"), archived]),
    );
    let lister = |_: &ForgeSection| Ok(Box::new(Fake(owners.clone())) as Box<dyn Lister>);
    let (targets, errors) = targets(&file, &lister);
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(
        targets,
        vec![Target {
            name: "a/one".into(),
            forge: "app".into()
        }]
    );
}
