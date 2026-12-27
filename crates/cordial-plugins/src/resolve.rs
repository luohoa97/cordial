//! Working out what installing one plugin actually installs: an ordered plan, dependencies first,
//! or a refusal by name. Nothing is fetched.
//!
//! The order is also the start order of
//! [ADR-006](../../../docs/adr/ADR-006-plugin-events-and-first-party.md) (a subscriber whose
//! declarer has not started is refused), so keep it one order. [`Plan::pending`] drops steps
//! already installed, but the full order keeps them, as they must still start first.
//!
//! [`resolve`] builds a plan and [`Plan::refuse_ungranted`] refuses it, separately because a user
//! cannot approve a plan they have not seen. An installer should call [`plan`], which does both:
//! installing A must never quietly bring in B holding `assets.override`.

use crate::capability::Capability;
use crate::manifest::{Dependency, Requirement};
use crate::registry::{Entry, Index};
use semver::Version;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Why an install will not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// Nothing in the index publishes this id at all.
    Missing { id: String, needed_by: Option<String> },
    /// The index publishes it, but no version satisfies everything asked of it.
    Unsatisfiable { id: String, required: Vec<String>, available: Vec<Version> },
    /// The plugins depend on each other in a loop.
    Cycle { path: Vec<String> },
    /// Some plugin in the plan asks for capabilities the user has not granted
    /// it. `pulled_in_by` is set when it is not something the user asked for by
    /// name, which is the case this refusal mostly exists for.
    Ungranted { id: String, missing: Vec<Capability>, pulled_in_by: Option<String> },
    /// Resolution did not settle. Unreachable as the algorithm stands; kept because a hung
    /// installer is worse than one naming a bug.
    DidNotSettle,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::Missing { id, needed_by: Some(by) } => {
                write!(f, "{by} needs {id}, which no index publishes")
            }
            Refusal::Missing { id, needed_by: None } => {
                write!(f, "no index publishes {id}")
            }
            Refusal::Unsatisfiable { id, required, available } => write!(
                f,
                "nothing published for {id} satisfies {}; available: {}",
                required.join(" and "),
                available.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(", ")
            ),
            Refusal::Cycle { path } => {
                write!(f, "these plugins depend on each other in a loop: {}", path.join(" -> "))
            }
            Refusal::Ungranted { id, missing, pulled_in_by: Some(by) } => {
                write!(f, "installing {by} would also install {id}, which asks for {} — not granted", names(missing))
            }
            Refusal::Ungranted { id, missing, pulled_in_by: None } => {
                write!(f, "{id} asks for {} — not granted", names(missing))
            }
            Refusal::DidNotSettle => f.write_str("dependency resolution did not settle"),
        }
    }
}

fn names(caps: &[Capability]) -> String {
    caps.iter().map(|c| c.name()).collect::<Vec<_>>().join(", ")
}

/// What to install, in the order to install it.
#[derive(Debug, Clone)]
pub struct Plan<'a> {
    /// Dependencies first. Also the order to start them in; see the module note.
    pub steps: Vec<&'a Entry>,
    /// The ids the caller asked for by name, as against the ones pulled in.
    pub roots: BTreeSet<String>,
}

impl<'a> Plan<'a> {
    /// The steps not installed at **exactly** this version. Keeping a newer one quietly would run
    /// a plan other than the one the user approved.
    pub fn pending(&self, installed: &BTreeMap<String, Version>) -> Vec<&'a Entry> {
        self.steps.iter().copied().filter(|e| installed.get(&e.id) != Some(&e.version)).collect()
    }

    /// Every capability the whole plan asks for, per plugin.
    pub fn capabilities(&self) -> BTreeMap<String, BTreeSet<Capability>> {
        self.steps.iter().map(|e| (e.id.clone(), e.capabilities.clone())).collect()
    }

    /// Which plugin in the plan pulled `id` in, if it was not asked for by name.
    fn pulled_in_by(&self, id: &str) -> Option<String> {
        if self.roots.contains(id) {
            return None;
        }
        self.steps.iter().find(|e| e.dependencies.iter().any(|d| d.id == id)).map(|e| e.id.clone())
    }

    /// Refuse the plan if any step asks for something not in `granted` (what the user approved for
    /// this profile, including just now). Nothing here widens it, dependencies included.
    pub fn refuse_ungranted(&self, granted: &BTreeMap<String, BTreeSet<Capability>>) -> Result<(), Refusal> {
        let empty = BTreeSet::new();
        for step in &self.steps {
            let held = granted.get(&step.id).unwrap_or(&empty);
            let missing: Vec<Capability> = step.capabilities.difference(held).copied().collect();
            if !missing.is_empty() {
                return Err(Refusal::Ungranted {
                    id: step.id.clone(),
                    missing,
                    pulled_in_by: self.pulled_in_by(&step.id),
                });
            }
        }
        Ok(())
    }
}

/// Resolve `wanted` against `index`, and refuse anything the user has not
/// granted. This is the entry point an installer wants.
pub fn plan<'a>(
    index: &'a Index,
    wanted: &[Dependency],
    granted: &BTreeMap<String, BTreeSet<Capability>>,
) -> Result<Plan<'a>, Refusal> {
    let plan = resolve(index, wanted)?;
    plan.refuse_ungranted(granted)?;
    Ok(plan)
}

/// Resolve `wanted` against `index` without consulting grants, so a UI can show
/// the user what an install would contain before asking them to approve it.
///
/// [`newest`] refuses some sets that can be installed, so its refusal stands
/// only when [`search`] finds nothing either.
pub fn resolve<'a>(index: &'a Index, wanted: &[Dependency]) -> Result<Plan<'a>, Refusal> {
    newest(index, wanted).or_else(|refusal| {
        let roots: BTreeSet<String> = wanted.iter().map(|d| d.id.clone()).collect();
        let mut tries = MAX_TRIES;
        search(index, &roots, &mut wanted.iter().collect(), &mut BTreeMap::new(), &mut tries)
            .map(|steps| Plan { steps, roots })
            .ok_or(refusal)
    })
}

/// How many versions [`search`] tries before it gives up. The worst case is
/// exponential, and the index is somebody else's file.
const MAX_TRIES: usize = 10_000;

/// A set of versions that fit together, newest first, going back to an older
/// version of an earlier choice when a later one does not fit. `reqs` is what
/// `chosen` and the user ask for, and every version in `chosen` satisfies it.
fn search<'a: 'r, 'r>(
    index: &'a Index,
    roots: &BTreeSet<String>,
    reqs: &mut Vec<&'r Dependency>,
    chosen: &mut BTreeMap<String, &'a Entry>,
    tries: &mut usize,
) -> Option<Vec<&'a Entry>> {
    let Some(id) = reqs.iter().map(|d| &d.id).find(|id| !chosen.contains_key(*id)) else {
        return order(chosen, roots).ok();
    };
    let mut offers: Vec<&Entry> =
        index.offers(id).filter(|e| reqs.iter().all(|d| d.id != e.id || d.req.matches(&e.version))).collect();
    offers.sort_by(|a, b| b.version.cmp(&a.version));
    for entry in offers {
        *tries = tries.checked_sub(1)?;
        if entry.dependencies.iter().any(|d| chosen.get(&d.id).is_some_and(|e| !d.req.matches(&e.version))) {
            continue;
        }
        let before = reqs.len();
        reqs.extend(&entry.dependencies);
        chosen.insert(entry.id.clone(), entry);
        if let Some(steps) = search(index, roots, reqs, chosen, tries) {
            return Some(steps);
        }
        chosen.remove(&entry.id);
        reqs.truncate(before);
    }
    None
}

/// The newest version of everything, lowered as requirements come in. A
/// requirement stays when the version that made it is lowered, so this can
/// refuse a set that fits.
fn newest<'a>(index: &'a Index, wanted: &[Dependency]) -> Result<Plan<'a>, Refusal> {
    let mut reqs: BTreeMap<String, Vec<(Option<String>, Requirement)>> = BTreeMap::new();
    for d in wanted {
        reqs.entry(d.id.clone()).or_default().push((None, d.req.clone()));
    }
    let roots: BTreeSet<String> = wanted.iter().map(|d| d.id.clone()).collect();

    // Requirements only accumulate and each can only remove candidates, so chosen versions never
    // go up and the loop settles. The bound guards that proof.
    let bound = index.entries.len().saturating_mul(index.entries.len()) + wanted.len() + 8;
    let mut chosen: BTreeMap<String, &Entry> = BTreeMap::new();
    let mut settled = false;
    for _ in 0..bound {
        let mut changed = false;
        for id in reqs.keys().cloned().collect::<Vec<_>>() {
            let rs = &reqs[&id];
            let held: Vec<&Requirement> = rs.iter().map(|(_, r)| r).collect();
            let Some(best) = index.best_match(&id, &held) else {
                return Err(if index.offers(&id).next().is_some() {
                    Refusal::Unsatisfiable {
                        id: id.clone(),
                        required: rs
                            .iter()
                            .map(|(by, r)| match by {
                                Some(by) => format!("{by}'s {r}"),
                                None => r.to_string(),
                            })
                            .collect(),
                        available: index.offers(&id).map(|e| e.version.clone()).collect(),
                    }
                } else {
                    Refusal::Missing { id: id.clone(), needed_by: rs.iter().find_map(|(by, _)| by.clone()) }
                });
            };
            if chosen.get(&id).map(|e| &e.version) != Some(&best.version) {
                chosen.insert(id.clone(), best);
                changed = true;
            }
        }
        for (id, entry) in chosen.clone() {
            for d in &entry.dependencies {
                let held = reqs.entry(d.id.clone()).or_default();
                let mine = (Some(id.clone()), d.req.clone());
                if !held.contains(&mine) {
                    held.push(mine);
                    changed = true;
                }
            }
        }
        if !changed {
            settled = true;
            break;
        }
    }
    if !settled {
        return Err(Refusal::DidNotSettle);
    }

    order(&chosen, &roots).map(|steps| Plan { steps, roots })
}

/// Depth-first post-order, which is dependencies-first and finds cycles in the
/// same pass. Sorted at every branch so two runs over one index agree.
fn order<'a>(chosen: &BTreeMap<String, &'a Entry>, roots: &BTreeSet<String>) -> Result<Vec<&'a Entry>, Refusal> {
    let mut marks: BTreeMap<&str, Mark> = BTreeMap::new();
    let mut out: Vec<&'a Entry> = Vec::new();
    // Only what the roots reach through the chosen versions. `chosen` can also
    // hold a dependency of a version that was later rejected.
    for id in roots {
        visit(id, chosen, &mut marks, &mut Vec::new(), &mut out)?;
    }
    Ok(out)
}

#[derive(Clone, Copy, PartialEq)]
enum Mark {
    Open,
    Done,
}

fn visit<'a>(
    id: &str,
    chosen: &BTreeMap<String, &'a Entry>,
    marks: &mut BTreeMap<&'a str, Mark>,
    stack: &mut Vec<String>,
    out: &mut Vec<&'a Entry>,
) -> Result<(), Refusal> {
    let Some(entry) = chosen.get(id) else {
        return Ok(());
    };
    match marks.get(id) {
        Some(Mark::Done) => return Ok(()),
        Some(Mark::Open) => {
            // Reported from where the loop closes, so the message names every
            // plugin in it rather than only the one we happened to start from.
            let from = stack.iter().position(|s| s.as_str() == id).unwrap_or(0);
            let mut path: Vec<String> = stack[from..].to_vec();
            path.push(id.to_string());
            return Err(Refusal::Cycle { path });
        }
        None => {}
    }
    marks.insert(entry.id.as_str(), Mark::Open);
    stack.push(entry.id.clone());
    for d in &entry.dependencies {
        visit(&d.id, chosen, marks, stack, out)?;
    }
    stack.pop();
    marks.insert(entry.id.as_str(), Mark::Done);
    out.push(*entry);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::Index;

    /// id, version, requested capabilities, dependencies. The url and hash are derived, and
    /// nothing here looks at them.
    type Published<'a> = (&'a str, &'a str, &'a [&'a str], &'a [(&'a str, &'a str)]);

    fn index(entries: &[Published<'_>]) -> Index {
        let mut plugins = Vec::new();
        for (n, (id, version, caps, deps)) in entries.iter().enumerate() {
            let caps = caps.iter().map(|c| format!("\"{c}\"")).collect::<Vec<_>>().join(",");
            let deps = deps.iter().map(|(d, r)| format!("\"{d}\":\"{r}\"")).collect::<Vec<_>>().join(",");
            plugins.push(format!(
                r#"{{"id":"{id}","version":"{version}","capabilities":[{caps}],
                    "dependencies":{{{deps}}},
                    "url":"https://x.invalid/{id}-{version}.tar.zst",
                    "hash":"sha256:{:064x}"}}"#,
                n + 1
            ));
        }
        Index::parse_unverified(&format!(r#"{{"format":1,"plugins":[{}]}}"#, plugins.join(","))).unwrap()
    }

    fn want(id: &str, req: &str) -> Vec<Dependency> {
        vec![Dependency::new(id, req).unwrap()]
    }

    fn ids(plan: &Plan<'_>) -> Vec<String> {
        plan.steps.iter().map(|e| e.id.clone()).collect()
    }

    fn granting(pairs: &[(&str, &[&str])]) -> BTreeMap<String, BTreeSet<Capability>> {
        pairs
            .iter()
            .map(|(id, caps)| (id.to_string(), caps.iter().map(|c| Capability::parse(c).unwrap()).collect()))
            .collect()
    }

    #[test]
    fn a_dependency_is_installed_before_the_plugin_that_needs_it() {
        // Which is also the order they have to start in: a subscriber whose
        // declarer has not started yet is refused at subscribe time (ADR-006).
        let i = index(&[("app", "1.0.0", &[], &[("lib", "^1.0.0")]), ("lib", "1.2.0", &[], &[])]);
        let p = resolve(&i, &want("app", "^1.0.0")).unwrap();
        assert_eq!(ids(&p), ["lib", "app"]);
    }

    #[test]
    fn a_missing_dependency_is_named_rather_than_skipped() {
        let i = index(&[("app", "1.0.0", &[], &[("lib", "^1.0.0")])]);
        let e = resolve(&i, &want("app", "^1.0.0")).unwrap_err();
        assert_eq!(e, Refusal::Missing { id: "lib".into(), needed_by: Some("app".into()) }, "{e}");
    }

    #[test]
    fn an_unsatisfiable_constraint_is_refused_with_what_was_on_offer() {
        let i = index(&[("app", "1.0.0", &[], &[("lib", "^2.0.0")]), ("lib", "1.2.0", &[], &[])]);
        let e = resolve(&i, &want("app", "^1.0.0")).unwrap_err();
        match e {
            Refusal::Unsatisfiable { id, available, .. } => {
                assert_eq!(id, "lib");
                assert_eq!(available, [Version::new(1, 2, 0)]);
            }
            other => panic!("expected an unsatisfiable constraint, got {other}"),
        }
    }

    #[test]
    fn two_dependents_wanting_incompatible_versions_are_refused_not_installed_twice() {
        // A plugin lives at `plugins/<id>/`, so there is one copy of it and
        // exactly one version can win. Choosing one silently would leave the
        // other dependent running against a version it said it could not use.
        let i = index(&[
            ("app", "1.0.0", &[], &[("one", "^1.0.0"), ("two", "^1.0.0")]),
            ("one", "1.0.0", &[], &[("lib", "^1.0.0")]),
            ("two", "1.0.0", &[], &[("lib", "^2.0.0")]),
            ("lib", "1.0.0", &[], &[]),
            ("lib", "2.0.0", &[], &[]),
        ]);
        let e = resolve(&i, &want("app", "^1.0.0")).unwrap_err();
        assert!(matches!(e, Refusal::Unsatisfiable { ref id, .. } if id == "lib"), "{e}");
    }

    #[test]
    fn a_cycle_is_refused_and_the_loop_is_named() {
        let i = index(&[("a", "1.0.0", &[], &[("b", "^1.0.0")]), ("b", "1.0.0", &[], &[("a", "^1.0.0")])]);
        let e = resolve(&i, &want("a", "^1.0.0")).unwrap_err();
        match e {
            Refusal::Cycle { path } => {
                assert!(path.contains(&"a".to_string()) && path.contains(&"b".to_string()));
            }
            other => panic!("expected a cycle, got {other}"),
        }
    }

    #[test]
    fn a_plugin_depending_on_itself_is_a_cycle_rather_than_a_hang() {
        let i = index(&[("a", "1.0.0", &[], &[("a", "^1.0.0")])]);
        assert!(matches!(resolve(&i, &want("a", "^1.0.0")), Err(Refusal::Cycle { .. })));
    }

    #[test]
    fn a_dependency_cannot_smuggle_in_a_capability_the_user_did_not_grant() {
        // Approving a plugin that wants `log` must not end with one holding `assets.override`.
        let i = index(&[
            ("app", "1.0.0", &["log"], &[("sneaky", "^1.0.0")]),
            ("sneaky", "1.0.0", &["assets.override"], &[]),
        ]);
        let granted = granting(&[("app", &["log"])]);
        let e = plan(&i, &want("app", "^1.0.0"), &granted).unwrap_err();
        assert_eq!(
            e,
            Refusal::Ungranted {
                id: "sneaky".into(),
                missing: vec![Capability::AssetsOverride],
                pulled_in_by: Some("app".into()),
            },
            "{e}"
        );
        // And it installs once that capability is granted to it by name.
        let granted = granting(&[("app", &["log"]), ("sneaky", &["assets.override"])]);
        assert_eq!(ids(&plan(&i, &want("app", "^1.0.0"), &granted).unwrap()), ["sneaky", "app"]);
    }

    #[test]
    fn resolution_without_grants_still_reports_the_whole_plan() {
        // Because a user cannot approve a plan they have not been shown, and
        // the plan is what resolution produces.
        let i = index(&[
            ("app", "1.0.0", &["log"], &[("sneaky", "^1.0.0")]),
            ("sneaky", "1.0.0", &["assets.override"], &[]),
        ]);
        let p = resolve(&i, &want("app", "^1.0.0")).unwrap();
        assert_eq!(ids(&p), ["sneaky", "app"]);
        assert!(p.capabilities()["sneaky"].contains(&Capability::AssetsOverride));
        assert!(p.refuse_ungranted(&granting(&[("app", &["log"])])).is_err());
    }

    #[test]
    fn what_is_already_installed_is_not_downloaded_again_but_still_starts_first() {
        let i = index(&[("app", "1.0.0", &[], &[("lib", "^1.0.0")]), ("lib", "1.2.0", &[], &[])]);
        let p = resolve(&i, &want("app", "^1.0.0")).unwrap();
        let installed: BTreeMap<String, Version> = [("lib".to_string(), Version::new(1, 2, 0))].into_iter().collect();
        assert_eq!(p.pending(&installed).iter().map(|e| e.id.clone()).collect::<Vec<_>>(), ["app"]);
        assert_eq!(ids(&p), ["lib", "app"], "the start order still contains it");
    }

    #[test]
    fn an_installed_version_the_plan_did_not_choose_is_still_pending() {
        // Keeping a newer copy quietly would mean the plan that ran is not the
        // plan the user approved.
        let i = index(&[("lib", "1.0.0", &[], &[])]);
        let p = resolve(&i, &want("lib", "=1.0.0")).unwrap();
        let installed: BTreeMap<String, Version> = [("lib".to_string(), Version::new(2, 0, 0))].into_iter().collect();
        assert_eq!(p.pending(&installed).len(), 1);
    }

    #[test]
    fn a_dependency_of_a_rejected_version_is_not_installed() {
        // `a` 1.1.0 is chosen first and needs `b`; `c` then holds `a` at 1.0.0,
        // which does not.
        let i = index(&[
            ("app", "1.0.0", &[], &[("a", "^1.0.0"), ("c", "^1.0.0")]),
            ("a", "1.0.0", &[], &[]),
            ("a", "1.1.0", &[], &[("b", "^1.0.0")]),
            ("b", "1.0.0", &[], &[]),
            ("c", "1.0.0", &[], &[("a", "=1.0.0")]),
        ]);
        let p = resolve(&i, &want("app", "^1.0.0")).unwrap();
        assert_eq!(ids(&p), ["a", "c", "app"]);
    }

    #[test]
    fn a_requirement_of_a_rejected_version_does_not_refuse_the_install() {
        // As above, but nothing published satisfies what `a` 1.1.0 asks of `b`.
        let i = index(&[
            ("app", "1.0.0", &[], &[("a", "^1.0.0"), ("c", "^1.0.0")]),
            ("a", "1.0.0", &[], &[]),
            ("a", "1.1.0", &[], &[("b", "^2.0.0")]),
            ("b", "1.0.0", &[], &[]),
            ("c", "1.0.0", &[], &[("a", "=1.0.0")]),
        ]);
        let p = resolve(&i, &want("app", "^1.0.0")).unwrap();
        assert_eq!(ids(&p), ["a", "c", "app"]);
        assert_eq!(p.steps[0].version, Version::new(1, 0, 0));
    }

    #[test]
    fn a_later_conflict_goes_back_to_an_older_version_of_an_earlier_choice() {
        // `lib` 2.0.0 is out because of `two`, so `one` has to be the version
        // that can use 1.0.0.
        let i = index(&[
            ("app", "1.0.0", &[], &[("one", "^1.0.0"), ("two", "^1.0.0")]),
            ("one", "1.0.0", &[], &[("lib", "^1.0.0")]),
            ("one", "1.1.0", &[], &[("lib", "^2.0.0")]),
            ("two", "1.0.0", &[], &[("lib", "^1.0.0")]),
            ("lib", "1.0.0", &[], &[]),
            ("lib", "2.0.0", &[], &[]),
        ]);
        let p = resolve(&i, &want("app", "^1.0.0")).unwrap();
        let steps: Vec<String> = p.steps.iter().map(|e| format!("{} {}", e.id, e.version)).collect();
        assert_eq!(steps, ["lib 1.0.0", "one 1.0.0", "two 1.0.0", "app 1.0.0"]);
    }

    #[test]
    fn an_index_built_to_be_slow_is_refused_rather_than_searched_for_ever() {
        // Twenty plugins of ten versions each, and then one that cannot be had:
        // every combination would be 10^20 tries.
        let names: Vec<String> = (0..20).map(|n| format!("p{n:02}")).collect();
        let versions: Vec<String> = (0..10).map(|n| format!("1.{n}.0")).collect();
        let mut deps: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "^1.0.0")).collect();
        deps.push(("zz", "^2.0.0"));
        let mut entries: Vec<Published<'_>> = vec![("app", "1.0.0", &[], &deps), ("zz", "1.0.0", &[], &[])];
        for name in &names {
            entries.extend(versions.iter().map(|v| (name.as_str(), v.as_str(), &[][..], &[][..])));
        }
        let i = index(&entries);
        let e = resolve(&i, &want("app", "^1.0.0")).unwrap_err();
        assert!(matches!(e, Refusal::Unsatisfiable { ref id, .. } if id == "zz"), "{e}");
    }

    #[test]
    fn a_diamond_resolves_to_one_shared_copy() {
        // ADR-006 is explicit that a dependency is "resolved once, shared, not
        // restarted per dependent"; the plan has to say the same.
        let i = index(&[
            ("app", "1.0.0", &[], &[("one", "^1.0.0"), ("two", "^1.0.0")]),
            ("one", "1.0.0", &[], &[("lib", "^1.0.0")]),
            ("two", "1.0.0", &[], &[("lib", "^1.2.0")]),
            ("lib", "1.0.0", &[], &[]),
            ("lib", "1.4.0", &[], &[]),
        ]);
        let p = resolve(&i, &want("app", "^1.0.0")).unwrap();
        assert_eq!(ids(&p), ["lib", "one", "two", "app"]);
        assert_eq!(p.steps[0].version, Version::new(1, 4, 0));
    }
}
