//! The safe recipient order for a pull request waiting on its review marker.

use crate::classify::Class;

/// A recipient that cannot route a notice to the owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Coordinator,
    Developers,
}

/// The first recipient for an awaiting-review class.
pub fn target(class: Class) -> Option<Target> {
    (class == Class::AwaitingReview).then_some(Target::Coordinator)
}

/// The only allowed fallback if the coordinator cannot receive the notice.
pub const FALLBACK: Target = Target::Developers;

#[cfg(test)]
mod tests {
    use super::{FALLBACK, Target, target};
    use crate::classify::Class;

    #[test]
    fn awaiting_review_targets_coordinator_then_developers_only() {
        assert_eq!(target(Class::AwaitingReview), Some(Target::Coordinator));
        assert_eq!(FALLBACK, Target::Developers);
        assert_eq!(target(Class::Red), None);
    }
}
