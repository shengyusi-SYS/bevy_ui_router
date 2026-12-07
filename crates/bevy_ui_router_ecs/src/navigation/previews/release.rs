use bevy_ecs::{
    entity::{Entity, EntityHashSet},
    hierarchy::{ChildOf, Children},
    world::World,
};

use crate::{
    branch_transaction::PreparedBranch,
    cleanup::cleanup_claim_has_exact_authority,
    registry::{
        EntityLifecycle, RouteEntityRegistry, apply_prepared_exact_registry_retirement,
        prepare_exact_registry_retirement,
    },
};

/// Release the exact fresh branch behind a healthy, already hidden preview.
/// Borrowed retained frames remain in the router inventory. The ordinary
/// failure ledger owns release when the shared slot or the branch has drifted.
pub(super) fn release_branch(
    world: &mut World,
    branch: &PreparedBranch,
) -> Option<Vec<(Entity, Entity)>> {
    let Some(root) = branch.first_frame() else {
        return branch.child_slots().is_empty().then(Vec::new);
    };

    let mount = root.mount_binding();
    let slot = mount.slot();
    let registry = world.resource::<RouteEntityRegistry>();
    // The normal shared-slot case has a live sibling. An empty slot or a
    // provisional outer outlet needs the existing mount-parent settlement.
    let siblings: Vec<_> = world
        .get::<Children>(slot)?
        .iter()
        .copied()
        .filter(|entity| *entity != root.shell())
        .collect();
    if siblings.is_empty()
        || mount.slot_claim().lifecycle() != EntityLifecycle::Active
        || !registry
            .record(slot)
            .is_some_and(|record| record.claim() == *mount.slot_claim())
        || !cleanup_claim_has_exact_authority(world, mount.slot_claim())
    {
        return None;
    }

    let owned_mounts: Vec<_> = branch
        .frames()
        .iter()
        .map(|frame| (frame.mount_binding().slot(), frame.shell()))
        .collect();
    let mut owned = EntityHashSet::default();
    let mut claims = Vec::new();
    for frame in branch.frames() {
        for (claim, parent) in frame.cleanup_members() {
            if claim.lifecycle() != EntityLifecycle::PreparedInert
                || world.get::<ChildOf>(claim.entity()).map(ChildOf::parent) != Some(parent)
                || !cleanup_claim_has_exact_authority(world, claim)
                || !owned.insert(claim.entity())
            {
                return None;
            }
            claims.push(claim.clone());
        }
        #[cfg(feature = "bsn")]
        if let Some(content) = frame.native_root() {
            let entities =
                crate::presentation::native_frame::collect_content(world, frame.frame(), content)
                    .ok()?;
            owned.extend(entities);
        }
    }
    for slot in branch.child_slots() {
        let claim = slot.slot_claim();
        if !owned.contains(&slot.anchor())
            || world.get::<ChildOf>(slot.slot()).map(ChildOf::parent) != Some(slot.anchor())
            || !cleanup_claim_has_exact_authority(world, claim)
            || !owned.insert(slot.slot())
        {
            return None;
        }
        claims.push(claim.clone());
    }
    let retirement = prepare_exact_registry_retirement(registry, claims).ok()?;

    // Enumerate the existing hierarchy once. Explicit child-first removal
    // keeps the write set bounded even if a removal hook changes a relation.
    let mut tree = vec![(root.shell(), slot)];
    let mut next = 0;
    while let Some(&(entity, parent)) = tree.get(next) {
        if !owned.remove(&entity)
            || world.get::<ChildOf>(entity).map(ChildOf::parent) != Some(parent)
        {
            return None;
        }
        if let Some(children) = world.get::<Children>(entity) {
            tree.extend(children.iter().copied().map(|child| (child, entity)));
        }
        next += 1;
    }
    if !owned.is_empty() {
        return None;
    }

    for (entity, parent) in tree.into_iter().rev() {
        if world.get::<ChildOf>(entity).map(ChildOf::parent) != Some(parent)
            || world
                .get::<Children>(entity)
                .is_some_and(|children| !children.is_empty())
            || !world.despawn(entity)
        {
            return None;
        }
        world.flush();
    }
    if !world
        .get::<Children>(slot)
        .is_some_and(|children| children.iter().copied().eq(siblings))
    {
        return None;
    }
    apply_prepared_exact_registry_retirement(
        &mut world.resource_mut::<RouteEntityRegistry>(),
        retirement,
    );
    Some(owned_mounts)
}
