//! Splits plan tasks into the connected components (independent groups) of the dependency graph.

use super::model::Task;

/// Splits task keys into independent groups. `depends_on` counts as an undirected edge; groups are
/// ordered by the plan order of their first task, plan order is kept within a group.
/// A dependency on a key that does not exist is ignored.
pub fn groups(tasks: &[Task]) -> Vec<Vec<String>> {
    let n = tasks.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(p: &mut [usize], mut i: usize) -> usize {
        while p[i] != i {
            p[i] = p[p[i]];
            i = p[i];
        }
        i
    }
    for (i, t) in tasks.iter().enumerate() {
        for dep in &t.depends_on {
            if let Some(j) = tasks.iter().position(|o| o.key.eq_ignore_ascii_case(dep.trim())) {
                let (a, b) = (find(&mut parent, i), find(&mut parent, j));
                if a != b {
                    // The root is always the task that comes first in plan order
                    parent[a.max(b)] = a.min(b);
                }
            }
        }
    }
    let mut out: Vec<(usize, Vec<String>)> = Vec::new();
    for (i, t) in tasks.iter().enumerate() {
        let root = find(&mut parent, i);
        match out.iter_mut().find(|(r, _)| *r == root) {
            Some((_, g)) => g.push(t.key.clone()),
            None => out.push((root, vec![t.key.clone()])),
        }
    }
    out.into_iter().map(|(_, g)| g).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::model::TaskState;

    fn t(key: &str, deps: &[&str]) -> Task {
        Task {
            id: key.into(),
            key: key.into(),
            title: key.into(),
            plan: String::new(),
            state: TaskState::Todo,
            depends_on: deps.iter().map(|d| d.to_string()).collect(),
            commit: None,
            note: None,
            fix: false,
            summary: None,
            tainted: false,
        }
    }

    #[test]
    fn independent_tasks_make_separate_groups() {
        // A, B(dep A), C  →  [[A,B],[C]]
        assert_eq!(
            groups(&[t("SF-1-1", &[]), t("SF-1-2", &["SF-1-1"]), t("SF-1-3", &[])]),
            vec![vec!["SF-1-1", "SF-1-2"], vec!["SF-1-3"]]
        );
    }

    #[test]
    fn transitive_and_reverse_order_join() {
        // 1, 2, 3(dep 1, 2) → single group
        assert_eq!(groups(&[t("SF-1-1", &[]), t("SF-1-2", &[]), t("SF-1-3", &["SF-1-1", "SF-1-2"])]).len(), 1);
    }

    #[test]
    fn unknown_dependency_is_ignored() {
        assert_eq!(groups(&[t("SF-1-1", &["SF-9-9"]), t("SF-1-2", &[])]).len(), 2);
    }

    #[test]
    fn case_insensitive_keys_join() {
        assert_eq!(groups(&[t("SF-1-1", &[]), t("SF-1-2", &["sf-1-1"])]).len(), 1);
    }

    #[test]
    fn empty_plan_has_no_groups() {
        assert!(groups(&[]).is_empty());
    }
}
