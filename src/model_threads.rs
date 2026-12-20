//! What lineworker does with review threads after a model repair of [`Case::Threads`]: which
//! threads the model addressed with evidence (and so may be resolved), which stay open, and the
//! reply-and-resolve writes. The model never resolves anything itself.

use crate::act::{Write, Writer};
use crate::model_prompt::ThreadAnswer;
use crate::model_repair::{ModelAttempt, ModelOutcome};
use crate::model_repair_decide::{Case, ThreadTask};
use crate::repair::{Task, last_lines, scrub, short};

/// The answers whose threads lineworker resolves: only after a push (a `FIXED` thread) or with
/// no change at all (a `NOT-A-PROBLEM` thread); never when the attempt failed.
fn resolvable<'a>(task: &'a Task, a: &'a ModelAttempt) -> Vec<(&'a ThreadTask, &'a ThreadAnswer)> {
    let pushed = matches!(a.outcome, ModelOutcome::Pushed { .. });
    if !pushed && a.outcome != ModelOutcome::Answered {
        return vec![];
    }
    a.answers
        .iter()
        // "Fixed" with no change is no evidence.
        .filter(|x| pushed || !x.fixed)
        .filter_map(|x| Some((task.threads.get(x.index)?, x)))
        .collect()
}

/// The threads of `task` that stay open after `a`.
pub(crate) fn left_open<'a>(task: &'a Task, a: &'a ModelAttempt) -> Vec<&'a ThreadTask> {
    let done: Vec<&str> = resolvable(task, a)
        .iter()
        .map(|(t, _)| t.id.as_str())
        .collect();
    task.threads
        .iter()
        .filter(|t| !done.contains(&t.id.as_str()))
        .collect()
}

/// `text` without what would ping someone or render a link on the forge.
pub(crate) fn plain(text: &str) -> String {
    text.replace('@', "@\u{200b}").replace("](", "] (")
}

/// Replies to and resolves the threads `a` addressed with evidence; the report's tail says how
/// many. A write that fails leaves its thread open (a person sees it) and is named.
pub(crate) fn resolve_threads(writer: &dyn Writer, task: &Task, a: &ModelAttempt) -> String {
    if task.case != Case::Threads {
        return String::new();
    }
    let mut done = 0;
    let mut errors = vec![];
    for (t, answer) in resolvable(task, a) {
        // The model's words come from reading untrusted code: no pings (`@name`) or links that
        // render, in a reply posted under lineworker's name.
        let evidence = plain(&scrub(&last_lines(&answer.evidence, 1)));
        let body = match (&a.outcome, answer.fixed) {
            (ModelOutcome::Pushed { commit }, true) => {
                format!("Fixed in {}: {evidence}", short(commit))
            }
            _ => format!("Not a problem: {evidence}"),
        };
        let write = Write::ResolveThread {
            number: task.number,
            thread_id: t.id.clone(),
            body: format!("{body}\n\n(answered by lineworker with a model)"),
        };
        match writer.write(&task.repo, &write) {
            Ok(()) => done += 1,
            Err(e) => errors.push(scrub(&last_lines(&e, 1))),
        }
    }
    let mut line = format!("; resolved {done} of {} threads", task.threads.len());
    if !errors.is_empty() {
        line.push_str(&format!(" (a resolve failed: {})", errors.join("; ")));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::plain;

    #[test]
    fn a_reply_carries_no_ping_or_link_from_the_models_words() {
        assert_eq!(plain("ask @alice"), "ask @\u{200b}alice");
        assert_eq!(plain("[x](http://e)"), "[x] (http://e)");
        assert_eq!(plain("plain"), "plain");
    }
}
