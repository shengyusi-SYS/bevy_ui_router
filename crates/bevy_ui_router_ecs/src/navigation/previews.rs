//! Interactive previews reuse the ordinary prepared route and publication path.

use super::*;
use crate::transition::{
    self, PreviewSurfaceOwner, RouteTransitionContext, TransitionSurfaceBinding,
};
use bevy_ui_router_core::request::RequestStatus;

mod release;

#[derive(Default)]
pub(super) struct PreviewWork {
    candidates: Vec<Candidate>,
    selected: Option<NavigationRequestId>,
}

struct Candidate {
    request: NavigationRequestId,
    prepared: Option<PreparedPreview>,
    visible: bool,
    cancelled: bool,
}

struct PreparedPreview {
    pending: PendingCommit,
    view: Option<(RouteTransitionContext, Vec<TransitionSurfaceBinding>)>,
    presentation: Option<PreviewSurfaceOwner>,
    restore_failed: bool,
}

/// Exact sibling claims owned by a parked candidate. Kept apart from the
/// navigation resource so staging and cleanup scopes can read these proofs.
#[derive(Resource, Default)]
struct ParkedShells(
    Vec<(
        NavigationRequestId,
        Entity,
        crate::registry::ExactRegistryClaim,
    )>,
);

fn register_shells(world: &mut World, request: NavigationRequestId, pending: &PendingCommit) {
    let shells = pending.branch.frames().iter().filter_map(|frame| {
        let claim = frame
            .claims()
            .find(|claim| claim.entity() == frame.shell())?;
        Some((request, frame.mount_binding().slot(), claim.clone()))
    });
    world.init_resource::<ParkedShells>();
    world.resource_mut::<ParkedShells>().0.extend(shells);
}

fn forget_shells(world: &mut World, request: NavigationRequestId) {
    if let Some(mut parked) = world.get_resource_mut::<ParkedShells>() {
        parked.0.retain(|(owner, _, _)| *owner != request);
    }
}

pub(crate) fn parked_shell_at(
    world: &World,
    slot: Entity,
    claim: &crate::registry::ExactRegistryClaim,
) -> bool {
    world.get_resource::<ParkedShells>().is_some_and(|parked| {
        parked
            .0
            .iter()
            .any(|(_, expected_slot, expected)| *expected_slot == slot && expected == claim)
    })
}

pub(crate) fn parked_shell_claims(
    world: &World,
    slot: Entity,
) -> impl Iterator<Item = &crate::registry::ExactRegistryClaim> {
    world
        .get_resource::<ParkedShells>()
        .into_iter()
        .flat_map(move |parked| {
            parked
                .0
                .iter()
                .filter_map(move |(_, expected_slot, claim)| {
                    (*expected_slot == slot).then_some(claim)
                })
        })
}

impl PreviewWork {
    pub(super) fn cancel_all(&mut self) {
        self.selected = None;
        for candidate in &mut self.candidates {
            candidate.cancelled = true;
        }
    }

    pub(super) fn can_collect(&self) -> bool {
        self.candidates.is_empty()
            || self
                .candidates
                .iter()
                .any(|candidate| candidate.prepared.is_none())
    }

    fn candidate_mut(&mut self, request: NavigationRequestId) -> Option<&mut Candidate> {
        self.candidates
            .iter_mut()
            .find(|candidate| candidate.request == request)
    }
}

impl RouterNavigation {
    /// Provisional staging and cancellation leave the published route usable.
    pub fn is_preview(&self, router: RouterHandle, request: NavigationRequestId) -> bool {
        self.entries
            .iter()
            .find(|entry| entry.handle == router)
            .is_some_and(|entry| {
                entry
                    .previews
                    .candidates
                    .iter()
                    .any(|candidate| candidate.request == request)
                    || entry.preview_cleanup == Some(request)
            })
    }
    /// Stage a Push. Its history effect is applied only by `commit_preview`.
    pub fn preview(
        &mut self,
        router: RouterHandle,
        destination: RouteLocation,
    ) -> Result<NavigationRequestId, NavigationEnqueueError> {
        let entry = self
            .entries
            .iter_mut()
            .find(|entry| entry.handle == router)
            .ok_or_else(|| {
                NavigationEnqueueError::new(NavigationEnqueueErrorKind::UnknownRouter)
            })?;
        if entry.active.is_none() || entry.previews.selected.is_some() {
            return Err(NavigationEnqueueError::new(
                NavigationEnqueueErrorKind::HostUnavailable,
            ));
        }
        let request = entry
            .engine
            .enqueue_preview(destination)
            .map_err(map_navigation_enqueue_error)?;
        entry.requests.push(request);
        entry.previews.candidates.push(Candidate {
            request,
            prepared: None,
            visible: false,
            cancelled: false,
        });
        Ok(request)
    }

    /// Surfaces of a staged candidate and its published source. Candidate
    /// surfaces can be positioned once enabled through `set_preview_visible`.
    pub fn preview_context(
        &self,
        router: RouterHandle,
        request: NavigationRequestId,
    ) -> Option<&RouteTransitionContext> {
        let entry = self.entries.iter().find(|entry| entry.handle == router)?;
        let candidate = entry
            .previews
            .candidates
            .iter()
            .find(|candidate| candidate.request == request && !candidate.cancelled)?;
        candidate
            .prepared
            .as_ref()?
            .view
            .as_ref()
            .map(|(context, _)| context)
    }

    /// Set the desired presentation visibility without activating the page.
    pub fn set_preview_visible(
        &mut self,
        router: RouterHandle,
        request: NavigationRequestId,
        visible: bool,
    ) {
        if let Some(candidate) = self
            .entries
            .iter_mut()
            .find(|entry| entry.handle == router)
            .and_then(|entry| entry.previews.candidate_mut(request))
        {
            candidate.visible = visible;
        }
    }

    /// Publish one candidate and discard its siblings via the regular lifecycle.
    pub fn commit_preview(&mut self, router: RouterHandle, request: NavigationRequestId) -> bool {
        let Some(entry) = self.entries.iter_mut().find(|entry| entry.handle == router) else {
            return false;
        };
        if !entry
            .previews
            .candidates
            .iter()
            .any(|candidate| candidate.request == request && !candidate.cancelled)
        {
            return false;
        }
        entry.previews.selected = Some(request);
        for candidate in &mut entry.previews.candidates {
            candidate.cancelled = candidate.request != request;
        }
        true
    }

    /// Discard a staged candidate without creating a history entry.
    pub fn cancel_preview(&mut self, router: RouterHandle, request: NavigationRequestId) {
        let Some(entry) = self.entries.iter_mut().find(|entry| entry.handle == router) else {
            return;
        };
        if let Some(candidate) = entry.previews.candidate_mut(request) {
            candidate.cancelled = true;
        }
        if entry.previews.selected == Some(request) {
            entry.previews.selected = None;
        }
    }

    /// True when the requested staged surfaces are currently displayed by the router.
    pub fn preview_is_visible(&self, router: RouterHandle, request: NavigationRequestId) -> bool {
        self.entries
            .iter()
            .find(|entry| entry.handle == router)
            .and_then(|entry| {
                entry
                    .previews
                    .candidates
                    .iter()
                    .find(|candidate| candidate.request == request)
            })
            .and_then(|candidate| candidate.prepared.as_ref())
            .is_some_and(|prepared| prepared.presentation.is_some())
    }
}

pub(super) fn park_ready(world: &mut World, handle: RouterHandle) -> bool {
    let request = {
        let navigation = world.resource::<RouterNavigation>();
        let Some(entry) = navigation
            .entries
            .iter()
            .find(|entry| entry.handle == handle)
        else {
            return false;
        };
        let Some(pending) = entry.pending_commit.as_ref() else {
            return false;
        };
        let Some(request) = pending
            .ticket
            .as_ref()
            .map(CommitTicket::request)
            .or_else(|| pending.final_task.as_ref().map(RootFrameTask::request))
        else {
            return false;
        };
        if !entry
            .previews
            .candidates
            .iter()
            .any(|candidate| candidate.request == request)
        {
            return false;
        }
        request
    };
    let view = transitions::capture_targets(world, handle)
        .filter(|(context, _)| !context.entering().is_empty());
    world.resource_scope(
        |world, mut navigation: bevy_ecs::change_detection::Mut<RouterNavigation>| {
            let entry = navigation
                .entries
                .iter_mut()
                .find(|entry| entry.handle == handle)
                .unwrap();
            let mut pending = entry.pending_commit.take().unwrap();
            let ticket = match (pending.ticket.take(), pending.final_task.take()) {
                (Some(ticket), _) => ticket,
                (None, Some(task)) => entry
                    .engine
                    .report_applied(task)
                    .expect("exact pending preview report"),
                (None, None) => unreachable!("preview request owns a ticket or final view report"),
            };
            if let Err((ticket, _)) = entry.engine.park_ready_navigation(ticket) {
                pending.ticket = Some(ticket);
                entry.pending_commit = Some(pending);
                return;
            }
            let candidate = entry.previews.candidate_mut(request).unwrap();
            candidate.cancelled |= view.is_none();
            register_shells(world, request, &pending);
            candidate.prepared = Some(PreparedPreview {
                pending,
                view,
                presentation: None,
                restore_failed: false,
            });
        },
    );
    true
}

pub(super) fn advance(world: &mut World) {
    if world
        .resource::<RouterNavigation>()
        .entries
        .iter()
        .all(|entry| entry.previews.candidates.is_empty())
    {
        return;
    }
    world.resource_scope(
        |world, mut navigation: bevy_ecs::change_detection::Mut<RouterNavigation>| {
            for entry in &mut navigation.entries {
                if entry.previews.candidates.is_empty() {
                    continue;
                }
                if entry
                    .host
                    .as_ref()
                    .is_none_or(|host| !current_host_binding_is_exact(world, host))
                {
                    entry.previews.cancel_all();
                }
                entry.previews.candidates.retain_mut(|candidate| {
                    if candidate.cancelled && entry.engine.cancel_queued_preview(candidate.request)
                    {
                        return false;
                    }
                    let running = entry
                        .engine
                        .request(candidate.request)
                        .is_some_and(|record| {
                            !matches!(
                                record.status(),
                                RequestStatus::Succeeded | RequestStatus::Failed(_)
                            )
                        });
                    if !running && let Some(prepared) = candidate.prepared.take() {
                        if let Some(owner) = prepared.presentation {
                            let _ = transition::hide_preview(world, owner);
                        }
                        forget_shells(world, candidate.request);
                    }
                    running
                });
                if entry.previews.selected.is_some_and(|request| {
                    !entry
                        .previews
                        .candidates
                        .iter()
                        .any(|candidate| candidate.request == request)
                }) {
                    entry.previews.selected = None;
                }
                for candidate in &mut entry.previews.candidates {
                    let Some(prepared) = candidate.prepared.as_mut() else {
                        continue;
                    };
                    let visible = candidate.visible && !candidate.cancelled;
                    if visible && prepared.presentation.is_none() {
                        let (context, bindings) = prepared
                            .view
                            .as_ref()
                            .expect("surface required for visible preview");
                        match transition::show_preview(world, context, bindings.clone()) {
                            Ok(owner) => prepared.presentation = Some(owner),
                            Err(_) => candidate.cancelled = true,
                        }
                    } else if !visible && let Some(owner) = prepared.presentation.take() {
                        prepared.restore_failed = transition::hide_preview(world, owner).is_err();
                        candidate.cancelled |= prepared.restore_failed;
                    }
                }
                resolve_ready(world, entry);
            }
        },
    );
}

fn resolve_ready(world: &mut World, entry: &mut RouterEntry) {
    if entry.pending_commit.is_some()
        || entry.pending_failed_branch.is_some()
        || entry.cleanup_ledger.is_some()
    {
        return;
    }
    let mut released = Vec::new();
    entry.previews.candidates.retain(|candidate| {
        let Some(prepared) = candidate.prepared.as_ref().filter(|prepared| {
            candidate.cancelled
                && prepared.view.is_some()
                && prepared.presentation.is_none()
                && !prepared.restore_failed
        }) else {
            return true;
        };
        if !entry.engine.can_release_parked_preview(candidate.request) {
            return true;
        }
        let Some(detached) = release::release_branch(world, &prepared.pending.branch) else {
            return true;
        };
        // No action or foreground owner changed since the disposal began.
        assert!(entry.engine.finish_released_preview(candidate.request));
        forget_shells(world, candidate.request);
        released.extend(detached);
        false
    });
    if !released.is_empty() {
        for candidate in &mut entry.previews.candidates {
            if let Some(prepared) = candidate.prepared.as_mut() {
                prepared.pending.branch.rebase_parked_mounts(&released);
            }
        }
    }
    if let Some(index) = entry
        .previews
        .candidates
        .iter()
        .position(|candidate| candidate.cancelled && candidate.prepared.is_some())
    {
        let request = entry.previews.candidates[index].request;
        if let Ok(discard) = entry.engine.discard_parked_navigation(request) {
            entry.preview_cleanup = Some(request);
            forget_shells(world, request);
            let pending = entry
                .previews
                .candidates
                .remove(index)
                .prepared
                .unwrap()
                .pending;
            let removed: Vec<_> = pending
                .branch
                .frames()
                .iter()
                .map(|frame| (frame.mount_binding().slot(), frame.shell()))
                .collect();
            for candidate in &mut entry.previews.candidates {
                if let Some(prepared) = candidate.prepared.as_mut() {
                    prepared.pending.branch.rebase_parked_mounts(&removed);
                }
            }
            entry.pending_failed_branch = Some(PendingFailedBranch {
                terminal: PendingFailedBranchTerminal::Request(discard),
                branch: failed_prepared_branch(pending, None),
            });
        }
        return;
    }
    if let [candidate] = entry.previews.candidates.as_mut_slice()
        && entry.previews.selected == Some(candidate.request)
        && candidate.prepared.is_some()
    {
        match entry.engine.resume_parked_navigation(candidate.request) {
            Ok(ticket) => {
                forget_shells(world, candidate.request);
                let mut prepared = entry.previews.candidates.pop().unwrap().prepared.unwrap();
                entry.previews.selected = None;
                if let Some(owner) = prepared.presentation.take() {
                    let _ = transition::hide_preview(world, owner);
                }
                prepared.pending.ticket = Some(ticket);
                entry.pending_commit = Some(prepared.pending);
            }
            Err(_) => candidate.cancelled = true,
        }
    }
}
