//! Temporary presentation of inactive native route candidates.

use bevy_camera::visibility::Visibility;
use bevy_ecs::{entity::Entity, resource::Resource, world::World};
use bevy_ui::{Display, Node};
use bevy_ui_router_core::frame::RouteFrameVersion;

use crate::{
    input::{RouterInputGate, native_ui_candidates::NativeUiInputProjection},
    registry::{EntityLifecycle, ExactRegistryClaim, QuarantineLeaseTable},
};

use super::{
    RouteTransitionContext, RouteTransitionId, TransitionSessionError, TransitionSurfaceBinding,
    presence::update_input_hint,
    surface::{SessionSurface, capture_surfaces, transition_surface_display},
};

/// The original visual hold. Navigation owns the corresponding lifecycle work
/// and consumes this hold before publication or disposal.
#[derive(Debug)]
pub(crate) struct PreviewSurfaceOwner(RouteTransitionId);

struct PreviewSession {
    id: RouteTransitionId,
    surfaces: Vec<SessionSurface>,
}

#[derive(Default, Resource)]
struct PreviewPresence {
    sessions: Vec<PreviewSession>,
    // A drifted surface may still contribute to native picking until the
    // lifecycle owner hides or removes it. These are input hints only.
    unrestored: Vec<Entity>,
}

pub(crate) fn show_preview(
    world: &mut World,
    context: &RouteTransitionContext,
    bindings: Vec<TransitionSurfaceBinding>,
) -> Result<PreviewSurfaceOwner, TransitionSessionError> {
    if context.entering().is_empty()
        || !world.contains_resource::<NativeUiInputProjection>()
        || !world.contains_resource::<RouterInputGate>()
        || !world.contains_resource::<QuarantineLeaseTable>()
    {
        return Err(TransitionSessionError::InvalidProjection);
    }
    let id = context.id();
    if world
        .get_resource::<PreviewPresence>()
        .is_some_and(|presence| presence.sessions.iter().any(|session| session.id == id))
    {
        return Err(TransitionSessionError::SessionBusy);
    }

    let mut surfaces = capture_surfaces(world, context, bindings)?;
    surfaces.retain(SessionSurface::is_entering);
    for surface in &surfaces {
        let target = surface.target();
        if !surface.can_show_preview(world)
            || transition_surface_display(
                world,
                target.frame(),
                target.surface(),
                surface.current_claim().lifecycle(),
            )
            .is_some()
        {
            return Err(TransitionSessionError::InvalidTarget(target.surface()));
        }
    }

    world.init_resource::<PreviewPresence>();
    world.resource_scope(
        |world, mut presence: bevy_ecs::change_detection::Mut<PreviewPresence>| {
            presence.sessions.push(PreviewSession {
                id: id.clone(),
                surfaces,
            });
            for surface in &presence.sessions.last().unwrap().surfaces {
                surface.show_preview(world);
            }
        },
    );
    update_input_hint(world);
    Ok(PreviewSurfaceOwner(id))
}

pub(crate) fn hide_preview(
    world: &mut World,
    owner: PreviewSurfaceOwner,
) -> Result<(), TransitionSessionError> {
    let index = world
        .get_resource::<PreviewPresence>()
        .and_then(|presence| {
            presence
                .sessions
                .iter()
                .position(|session| session.id == owner.0)
        })
        .ok_or(TransitionSessionError::MissingSession)?;
    let drift = world.resource_scope(
        |world, mut presence: bevy_ecs::change_detection::Mut<PreviewPresence>| {
            let session = presence.sessions.swap_remove(index);
            let mut drift = Vec::new();
            for surface in &session.surfaces {
                if !surface.restore_preview(world) {
                    let entity = surface.target().surface();
                    drift.push(entity);
                    if may_still_be_displayed(world, entity) {
                        presence.unrestored.push(entity);
                    }
                }
            }
            drift
        },
    );
    update_input_hint(world);
    if drift.is_empty() {
        Ok(())
    } else {
        Err(TransitionSessionError::SurfaceDrift(drift))
    }
}

/// A mount may recognize only a peer whose original preview claim and physical
/// shell still match. Other mount, ownership, and input checks stay in force.
pub(crate) fn is_preview_surface(world: &World, claim: &ExactRegistryClaim) -> bool {
    surfaces(world)
        .any(|surface| surface.current_claim() == claim && surface.preview_is_displayed(world))
}

pub(super) fn preview_surface_is_displayed(
    world: &World,
    frame: &RouteFrameVersion,
    shell: Entity,
    lifecycle: EntityLifecycle,
) -> bool {
    surfaces(world).any(|surface| {
        surface.target().surface() == shell
            && surface.target().frame() == frame
            && surface.current_claim().lifecycle() == lifecycle
            && surface.preview_is_displayed(world)
    })
}

fn surfaces(world: &World) -> impl Iterator<Item = &SessionSurface> {
    world
        .get_resource::<PreviewPresence>()
        .into_iter()
        .flat_map(|presence| &presence.sessions)
        .flat_map(|session| &session.surfaces)
}

pub(super) fn has_input_presence(world: &World) -> bool {
    world
        .get_resource::<PreviewPresence>()
        .is_some_and(|presence| !presence.sessions.is_empty() || !presence.unrestored.is_empty())
}

pub(super) fn reap_unrestored_presence(world: &mut World) -> bool {
    if world
        .get_resource::<PreviewPresence>()
        .is_none_or(|presence| presence.unrestored.is_empty())
    {
        return false;
    }
    world.resource_scope(
        |world, mut presence: bevy_ecs::change_detection::Mut<PreviewPresence>| {
            let before = presence.unrestored.len();
            presence
                .unrestored
                .retain(|entity| may_still_be_displayed(world, *entity));
            presence.unrestored.len() != before
        },
    )
}

fn may_still_be_displayed(world: &World, entity: Entity) -> bool {
    world.get_entity(entity).is_ok()
        && (world.get::<Visibility>(entity) != Some(&Visibility::Hidden)
            || world
                .get::<Node>(entity)
                .is_none_or(|node| node.display != Display::None))
}
