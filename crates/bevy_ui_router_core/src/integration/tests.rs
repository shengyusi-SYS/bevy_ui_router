use super::*;
use crate::admission::HostAdmissionIssuer;
use crate::engine::BackTargetBusyReceiverSlot;
use crate::frame::RouteFrameVersion;
use crate::ids::{CoreIdAllocator, RouteGeneration};
use crate::meta::ErrorBoundaryKey;
use crate::mount::MountIssuer;
use crate::prelude::{
    ActivePresentationKind, CleanupDisposition, FrameOrigin, HostTraceEventKind, NavigationPhase,
    NavigationTraceEventKind, RequestStatus, RouteLocation, RouteNodeOptions, RoutePattern,
    RouteTree, RouteViewKey, RouterAvailability,
};

fn tree(view: &RouteViewKey) -> RouteTree {
    RouteTree::builder()
        .root_with_options(
            RoutePattern::path("/").unwrap(),
            RouteNodeOptions::new().with_view(view.clone()),
        )
        .unwrap()
        .build()
        .unwrap()
}

#[cfg(feature = "test-support")]
#[test]
fn back_capacity_core_producer_slot_cannot_be_reacquired_after_install() {
    let view = RouteViewKey::new("back-capacity-core-producer-slot").unwrap();
    let fallback = RouteViewKey::new("back-capacity-core-producer-fallback").unwrap();
    let mut engine = RouterEngine::install(tree(&view), fallback).unwrap();
    let slot = engine
        .prepare_back_capacity_core_producer_slot()
        .expect("a fresh integration engine has one vacant Core producer slot");
    let (_observer, _issuer, core_producer, _facade) =
        crate::test_support::issue_back_capacity_order_channels();

    slot.install(core_producer);

    assert!(engine.prepare_back_capacity_core_producer_slot().is_none());
}

fn nested_tree() -> RouteTree {
    let mut builder = RouteTree::builder()
        .root_with_options(
            RoutePattern::path("/").unwrap(),
            RouteNodeOptions::new().with_view(RouteViewKey::new("layout").unwrap()),
        )
        .unwrap();
    let root = builder.root_id().unwrap();
    builder
        .route_with_options(
            root,
            RoutePattern::path("items/:id").unwrap(),
            RouteNodeOptions::new().with_view(RouteViewKey::new("item").unwrap()),
        )
        .unwrap();
    builder
        .route_with_options(
            root,
            RoutePattern::path("side/:id").unwrap(),
            RouteNodeOptions::new()
                .with_slot(RouteSlotKey::named("side").unwrap())
                .with_view(RouteViewKey::new("side-item").unwrap()),
        )
        .unwrap();
    builder.build().unwrap()
}

fn back_target_nested_tree() -> RouteTree {
    let mut builder = RouteTree::builder()
        .root_with_options(
            RoutePattern::path("/").unwrap(),
            RouteNodeOptions::new().with_view(RouteViewKey::new("layout").unwrap()),
        )
        .unwrap();
    let root = builder.root_id().unwrap();
    let items = builder
        .route_with_options(
            root,
            RoutePattern::path("items").unwrap(),
            RouteNodeOptions::new().with_view(RouteViewKey::new("items").unwrap()),
        )
        .unwrap();
    builder
        .route_with_options(
            items,
            RoutePattern::path(":id").unwrap(),
            RouteNodeOptions::new().with_view(RouteViewKey::new("item").unwrap()),
        )
        .unwrap();
    builder.build().unwrap()
}

fn back_target_bound_nested_tree() -> (RouteTree, crate::ids::RouteId, RouteViewKey) {
    let items_boundary = ErrorBoundaryKey::named("items-boundary").unwrap();
    let items_error_view = RouteViewKey::new("items-error").unwrap();
    let mut builder = RouteTree::builder()
        .root_with_options(
            RoutePattern::path("/").unwrap(),
            RouteNodeOptions::new().with_view(RouteViewKey::new("layout").unwrap()),
        )
        .unwrap();
    let root = builder.root_id().unwrap();
    let items = builder
        .route_with_options(
            root,
            RoutePattern::path("items").unwrap(),
            RouteNodeOptions::new()
                .with_view(RouteViewKey::new("items").unwrap())
                .with_error_view(items_boundary, items_error_view.clone()),
        )
        .unwrap();
    builder
        .route_with_options(
            items,
            RoutePattern::path(":id").unwrap(),
            RouteNodeOptions::new().with_view(RouteViewKey::new("item").unwrap()),
        )
        .unwrap();
    (builder.build().unwrap(), items, items_error_view)
}

fn confirmed_nested_engine() -> RouterEngine {
    let mut engine =
        RouterEngine::install(nested_tree(), RouteViewKey::new("fallback").unwrap()).unwrap();
    let token = engine.request_host_admission().unwrap();
    let grant = engine.grant_host_admission(&token).unwrap();
    engine.record_top_slot_registered(&grant).unwrap();
    engine.confirm_host(grant);
    engine
}

fn confirmed_back_target_nested_engine() -> RouterEngine {
    let mut engine = RouterEngine::install(
        back_target_nested_tree(),
        RouteViewKey::new("fallback").unwrap(),
    )
    .unwrap();
    let token = engine.request_host_admission().unwrap();
    let grant = engine.grant_host_admission(&token).unwrap();
    engine.record_top_slot_registered(&grant).unwrap();
    engine.confirm_host(grant);
    engine
}

fn confirmed_back_target_bound_nested_engine() -> (RouterEngine, crate::ids::RouteId, RouteViewKey)
{
    let (tree, items_route, items_error_view) = back_target_bound_nested_tree();
    let mut engine = RouterEngine::install(tree, RouteViewKey::new("fallback").unwrap()).unwrap();
    let token = engine.request_host_admission().unwrap();
    let grant = engine.grant_host_admission(&token).unwrap();
    engine.record_top_slot_registered(&grant).unwrap();
    engine.confirm_host(grant);
    (engine, items_route, items_error_view)
}

fn confirmed_nested_engine_with_lease() -> (RouterEngine, HostLease) {
    let mut engine =
        RouterEngine::install(nested_tree(), RouteViewKey::new("fallback").unwrap()).unwrap();
    let token = engine.request_host_admission().unwrap();
    let grant = engine.grant_host_admission(&token).unwrap();
    engine.record_top_slot_registered(&grant).unwrap();
    let lease = engine.confirm_host(grant);
    (engine, lease)
}

fn settle_idle_host_and_readmit(
    engine: &mut RouterEngine,
    lease: HostLease,
    revision: u64,
) -> HostLease {
    let history = engine.history().clone();
    let running = engine.snapshot().running_request();
    let roots = engine
        .active()
        .frames()
        .iter()
        .rev()
        .cloned()
        .collect::<Vec<_>>();
    let obligation_count = roots.len() + 1;
    let mut owner = None;
    assert!(
        engine
            .begin_idle_host_loss(
                lease,
                &CleanupManifest::new(roots, revision, obligation_count),
                |value| owner = Some(value)
            )
            .is_ok()
    );
    assert!(
        engine
            .complete_idle_host_loss(
                owner.unwrap(),
                IdleHostLossPhysicalFacts {
                    manifest_digest: revision,
                    obligation_count,
                    disposition: IdleHostLossPhysicalDisposition::Settled {
                        completion_digest: revision + 1,
                        settled_count: obligation_count
                    },
                },
                |_| ()
            )
            .is_ok()
    );
    assert_eq!(engine.history(), &history);
    assert_eq!(engine.snapshot().running_request(), running);
    let HostAdmissionSourcePermitOutcome::Ineligible { source, .. } =
        engine.issue_host_admission_source_permit()
    else {
        panic!("settled loss waits for a changed observation")
    };
    let observation = HostAdmissionUnavailableEvidenceProjection::host_lost(
        &source,
        Some(revision),
        revision,
        revision + 1,
    );
    let HostAdmissionUnavailableCauseBindOutcome::Bound(cause) =
        engine.bind_host_admission_unavailable_cause(source, &observation, ())
    else {
        panic!("changed candidate binds to the lost source")
    };
    assert!(matches!(
        engine.complete_observed_host_admission_unavailable(cause, || {}),
        HostAdmissionUnavailableObservedOutcome::Published(_)
    ));
    let HostAdmissionSourcePermitOutcome::Issued(permit) =
        engine.issue_host_admission_source_permit()
    else {
        panic!("changed source permits admission")
    };
    let token = engine
        .request_source_bound_host_admission(permit)
        .ok()
        .unwrap();
    let grant = engine
        .grant_source_bound_host_admission(token)
        .ok()
        .unwrap();
    engine
        .record_source_bound_top_slot_registered(&grant)
        .ok()
        .unwrap();
    let HostConfirmationPreparationOutcome::Prepared(prepared) =
        engine.prepare_host_confirmation(bind_granted_host_admission_source(grant, ()))
    else {
        panic!("exact admission prepares")
    };
    let HostAdmissionConfirmationCoreOutcome::Ready {
        installed: lease, ..
    } = engine.confirm_host_admission_with_binding(prepared, |(), lease| lease)
    else {
        panic!("exact admission installs one lease")
    };
    lease
}

#[test]
fn repeated_host_readmission_keeps_bounded_recent_trace_without_changing_requests_or_history() {
    let (mut engine, mut lease) = confirmed_nested_engine_with_lease();
    let request = settle_push(&mut engine, RouteLocation::new("/"));
    let history = engine.history().clone();
    let request_trace = engine.request(request).unwrap().trace().to_vec();
    for revision in 1..=128 {
        lease = settle_idle_host_and_readmit(&mut engine, lease, revision);
        let snapshot = engine.snapshot();
        assert!(snapshot.host().trace().len() <= 64);
        assert_eq!(
            snapshot.host().trace().last().unwrap().kind(),
            HostTraceEventKind::HostReady
        );
        assert_eq!(
            snapshot.host().trace().last().unwrap().version(),
            snapshot.host().version()
        );
        assert_eq!(engine.history(), &history);
        assert_eq!(
            engine.request(request).unwrap().status(),
            &RequestStatus::Succeeded
        );
        assert_eq!(engine.request(request).unwrap().trace(), request_trace);
    }
    assert!(engine.idle_host_loss_eligible());
    let next = settle_push(&mut engine, RouteLocation::new("/"));
    assert_eq!(
        engine.request(next).unwrap().status(),
        &RequestStatus::Succeeded
    );
    assert_eq!(engine.history().len(), history.len() + 1);
    drop(lease);
}

#[test]
fn top_slot_registration_dedup_survives_diagnostic_trace_eviction() {
    let (mut engine, grant) = ready_engine();
    engine.record_top_slot_registered(&grant).unwrap();
    for _ in 0..HOST_TRACE_RETENTION {
        engine.host_trace.push(HostTraceEvent::project(
            HostTraceEventKind::AdmissionRejected,
            None,
            None,
        ));
    }
    assert!(
        engine
            .snapshot()
            .host()
            .trace()
            .iter()
            .all(|event| { event.kind() != HostTraceEventKind::TopSlotRegistered })
    );
    assert_eq!(
        engine.record_top_slot_registered(&grant),
        Err(IntegrationError::Duplicate)
    );
    let _lease = engine.confirm_host(grant);
    assert!(engine.idle_host_loss_eligible());
}

fn foreign_report_task() -> (RouterEngine, RootFrameTask) {
    let mut engine = confirmed_nested_engine();
    engine.push(RouteLocation::new("/items/1")).unwrap();
    engine.collect();
    let EngineAction::FrameTask(task) = engine.action().unwrap() else {
        panic!("real normal task")
    };
    (engine, task)
}

#[test]
fn router_report_rejection_after_full_idle_diagnostics_returns_error() {
    let (mut engine, mut lease) = confirmed_nested_engine_with_lease();
    for revision in 1..=64 {
        lease = settle_idle_host_and_readmit(&mut engine, lease, revision as u64);
    }
    let (source, task) = foreign_report_task();
    let source_before = source.snapshot();
    let receiver_before = engine.snapshot();
    assert_eq!(
        engine.validate_report_identity(&task),
        Err(IntegrationError::Invalid)
    );
    assert_eq!(source.snapshot(), source_before);
    assert_eq!(engine.snapshot().history(), receiver_before.history());
    assert!(engine.idle_host_loss_eligible());
    assert_eq!(engine.router_diagnostics().len(), 64);
    // The rejected report has no authority to consume the current lease.
    settle_idle_host_and_readmit(&mut engine, lease, 100);
}

#[test]
fn mixed_router_diagnostics_keep_exact_report_dedup_until_its_event_is_evicted() {
    let (mut engine, mut lease) = confirmed_nested_engine_with_lease();
    for revision in 1..64 {
        lease = settle_idle_host_and_readmit(&mut engine, lease, revision as u64);
    }
    let (_source_a, task_a) = foreign_report_task();
    let (_source_b, task_b) = foreign_report_task();
    assert_eq!(
        engine.validate_report_identity(&task_a),
        Err(IntegrationError::Invalid)
    );
    assert_eq!(
        engine.validate_report_identity(&task_b),
        Err(IntegrationError::Invalid)
    );
    let retained = engine.router_diagnostics().to_vec();
    assert_eq!(
        engine.validate_report_identity(&task_a),
        Err(IntegrationError::Invalid)
    );
    assert_eq!(
        engine.router_diagnostics(),
        retained,
        "evicting an idle event must retain both report dedup records"
    );
    for revision in 100..164 {
        lease = settle_idle_host_and_readmit(&mut engine, lease, revision as u64);
    }
    assert!(
        engine
            .router_diagnostics()
            .iter()
            .all(|event| event.report_disposition().is_none())
    );
    assert_eq!(
        engine.validate_report_identity(&task_a),
        Err(IntegrationError::Invalid)
    );
    assert_eq!(
        engine
            .router_diagnostics()
            .iter()
            .filter(|event| event.report_disposition().is_some())
            .count(),
        1,
        "evicted reports can emit again"
    );
    assert_eq!(engine.router_diagnostics().len(), 64);
}

#[test]
fn initial_fallback_task_host_loss_preserves_roots_history_and_terminal_semantics() {
    for include_target in [false, true] {
        let (mut engine, grant) = ready_engine();
        engine.record_top_slot_registered(&grant).unwrap();
        let lease = engine.confirm_host(grant);
        settle_push(&mut engine, RouteLocation::new("/"));
        let retained_history = engine.history().clone();

        // Retire the first live host through the existing reconciled path:
        // no active presentation does not mean there has never been history.
        engine
            .push(RouteLocation::new("/").with_fragment("host-loss"))
            .unwrap();
        engine.collect();
        let EngineAction::FrameTask(_old_task) = engine.action().unwrap() else {
            panic!("changed root requires the actual applying task")
        };
        let roots = engine.authority_settlement_logical_roots();
        let cleanup = engine
            .begin_authority_settlement_for_cause_retaining(
                lease,
                PreCommitAuthorityCause::HostLost,
                CleanupManifest::new(roots, 0xFA20, 1),
                |_| {},
            )
            .unwrap();
        engine
            .complete_authority_cleanup(cleanup.complete(0xFA21, 1), || {})
            .unwrap();
        let HostAdmissionSourcePermitOutcome::Ineligible { source, .. } =
            engine.issue_host_admission_source_permit()
        else {
            panic!("HostLost remains closed until a changed candidate observation")
        };
        let observation =
            HostAdmissionUnavailableEvidenceProjection::host_lost(&source, Some(2), 0xFA20, 0xFA21);
        let HostAdmissionUnavailableCauseBindOutcome::Bound(cause) =
            engine.bind_host_admission_unavailable_cause(source, &observation, ())
        else {
            panic!("the changed host-candidate observation binds to the real lost source")
        };
        assert!(matches!(
            engine.complete_observed_host_admission_unavailable(cause, || {}),
            HostAdmissionUnavailableObservedOutcome::Published(_)
        ));
        let HostAdmissionSourcePermitOutcome::Issued(permit) =
            engine.issue_host_admission_source_permit()
        else {
            panic!("settled HostLost opens its source-bound admission")
        };
        let token = engine
            .request_source_bound_host_admission(permit)
            .ok()
            .expect("live source permit");
        let grant = engine
            .grant_source_bound_host_admission(token)
            .ok()
            .expect("live source token");
        engine
            .record_source_bound_top_slot_registered(&grant)
            .ok()
            .expect("real top-slot registration");
        let HostConfirmationPreparationOutcome::Prepared(prepared) =
            engine.prepare_host_confirmation(bind_granted_host_admission_source(grant, ()))
        else {
            panic!("exact source-bound confirmation prepares")
        };
        let HostAdmissionConfirmationCoreOutcome::Ready {
            installed: lease, ..
        } = engine.confirm_host_admission_with_binding(prepared, |(), lease| lease)
        else {
            panic!("source-bound confirmation installs the sole lease")
        };
        assert_eq!(engine.active().kind(), ActivePresentationKind::None);

        let request = engine.push(RouteLocation::new("/unmatched")).unwrap();
        engine.collect();
        let EngineAction::FrameTask(task) = engine.action().unwrap() else {
            panic!("unmatched navigation must issue the real fallback task")
        };
        assert_eq!(task.frame().origin(), &FrameOrigin::RouterFallback);
        let queued = engine.push(RouteLocation::new("/")).unwrap();
        let trigger = engine.failed_authority_trigger_for_task(&task).unwrap();
        let roots = if include_target {
            vec![task.frame().clone()]
        } else {
            Vec::new()
        };
        let installed = std::cell::Cell::new(false);
        let cleanup = engine
            .begin_failed_authority_settlement_for_cause_retaining(
                lease,
                trigger,
                PreCommitAuthorityCause::HostLost,
                CleanupManifest::new(roots.clone(), 0xFA22, 1),
                |_| installed.set(true),
            )
            .unwrap();
        assert!(installed.get());
        assert_eq!(cleanup.manifest_digest(), 0xFA22);
        engine
            .complete_authority_cleanup(cleanup.complete(0xFA23, 1), || {})
            .unwrap();
        assert_eq!(engine.history(), &retained_history);
        assert_eq!(engine.active().kind(), ActivePresentationKind::None);
        assert_eq!(
            engine.snapshot().availability(),
            &RouterAvailability::Unavailable(crate::prelude::RouterUnavailableReason::HostLost)
        );
        assert!(engine.snapshot().running_request().is_none());
        assert!(engine.action().is_none());
        for failed in [request, queued] {
            assert!(
                matches!(engine.request(failed).unwrap().status(), RequestStatus::Failed(failure) if failure.kind() == NavigationFailureKind::HostLost)
            );
            assert!(
                !engine
                    .request(failed)
                    .unwrap()
                    .trace()
                    .iter()
                    .any(|event| event.kind() == NavigationTraceEventKind::CommitPublished)
            );
        }
        assert!(engine.inspect_report_identity(&task).is_err());
        assert!(matches!(
            engine.issue_host_admission_source_permit(),
            HostAdmissionSourcePermitOutcome::Ineligible { .. }
        ));
    }
}

#[test]
fn initial_fallback_authority_requires_task_source_and_absent_active() {
    for with_active in [false, true] {
        let (mut engine, grant) = ready_engine();
        engine.record_top_slot_registered(&grant).unwrap();
        let lease = engine.confirm_host(grant);
        if with_active {
            settle_push(&mut engine, RouteLocation::new("/"));
        }
        engine.push(RouteLocation::new("/unmatched")).unwrap();
        engine.collect();
        let EngineAction::FrameTask(task) = engine.action().unwrap() else {
            panic!("fallback task expected")
        };
        let snapshot = engine.snapshot();
        let error = engine
            .begin_authority_settlement_for_cause_retaining(
                lease,
                PreCommitAuthorityCause::HostLost,
                CleanupManifest::new(vec![task.frame().clone()], 0xFA24, 1),
                |_| panic!("untriggered projectionless settlement must reject"),
            )
            .err()
            .expect("projectionless settlement needs its Task source");
        assert_eq!(error.kind(), BeginAuthoritySettlementErrorKind::WrongPhase);
        assert_eq!(engine.snapshot(), snapshot);
        let lease = error.into_owner();
        if with_active {
            let trigger = engine.failed_authority_trigger_for_task(&task).unwrap();
            let error = engine
                .begin_failed_authority_settlement_for_cause_retaining(
                    lease,
                    trigger,
                    PreCommitAuthorityCause::HostLost,
                    CleanupManifest::new(vec![task.frame().clone()], 0xFA25, 1),
                    |_| panic!("task-only roots do not cover a committed active presentation"),
                )
                .err()
                .expect("active presentation remains protected");
            assert_eq!(error.kind(), BeginAuthoritySettlementErrorKind::WrongPhase);
            assert_eq!(engine.snapshot(), snapshot);
            assert!(engine.inspect_report_identity(&task).is_ok());
        } else {
            let failure = engine
                .report_failed_with_physical_residual(
                    task,
                    ViewFailureKind::Apply,
                    "actual fallback apply failure",
                )
                .unwrap();
            let trigger = engine
                .failed_authority_trigger_for_cleanup(&failure)
                .unwrap();
            let error = engine
                .begin_failed_authority_settlement_for_cause_retaining(
                    lease,
                    trigger,
                    PreCommitAuthorityCause::HostLost,
                    CleanupManifest::new(failure.logical_roots().to_vec(), 0xFA26, 1),
                    |_| panic!("non-Task failed source does not gain projectionless authority"),
                )
                .err()
                .expect("non-Task projectionless source remains rejected");
            assert_eq!(error.kind(), BeginAuthoritySettlementErrorKind::WrongPhase);
            assert!(matches!(
                engine.prepare_failure_cleanup_retaining(
                    failure,
                    CleanupManifest::new(Vec::new(), 0xFA27, 1),
                ),
                FailureCleanupPrepareOutcome::Prepared(_)
            ));
        }
    }
}

#[test]
fn projectionless_fallback_active_source_requires_complete_roots_and_host_loss() {
    for rejection in ["omitted-active", "unstarted-target", "wrong-cause"] {
        let (mut engine, grant) = ready_engine();
        engine.record_top_slot_registered(&grant).unwrap();
        let lease = engine.confirm_host(grant);
        settle_push(&mut engine, RouteLocation::new("/"));
        let history = engine.history().clone();
        let roots = engine
            .active()
            .frames()
            .iter()
            .rev()
            .cloned()
            .collect::<Vec<_>>();
        let request = engine.push(RouteLocation::new("/unmatched")).unwrap();
        engine.collect();
        let EngineAction::FrameTask(task) = engine.action().unwrap() else {
            panic!("actual fallback task");
        };
        let trigger = engine
            .host_loss_trigger_for_unstarted_fallback_with_active(&task)
            .unwrap();
        let replay = trigger.testing_duplicate();
        let snapshot = engine.snapshot();
        let (invalid_roots, cause, expected) = match rejection {
            "omitted-active" => (
                Vec::new(),
                PreCommitAuthorityCause::HostLost,
                BeginAuthoritySettlementErrorKind::InvalidManifest,
            ),
            "unstarted-target" => (
                vec![task.frame().clone()],
                PreCommitAuthorityCause::HostLost,
                BeginAuthoritySettlementErrorKind::InvalidManifest,
            ),
            _ => (
                roots.clone(),
                PreCommitAuthorityCause::AuthorityLost,
                BeginAuthoritySettlementErrorKind::WrongPhase,
            ),
        };
        let error = engine
            .begin_failed_authority_settlement_for_cause_retaining(
                lease,
                trigger,
                cause,
                CleanupManifest::new(invalid_roots, 0xFAA1, 1),
                |_| panic!("invalid source cannot publish"),
            )
            .err()
            .expect("invalid source rejected");
        assert_eq!(error.kind(), expected);
        assert_eq!(engine.snapshot(), snapshot);
        assert!(engine.inspect_report_identity(&task).is_ok());
        let error = engine
            .begin_failed_authority_settlement_for_cause_retaining(
                error.into_owner(),
                replay,
                PreCommitAuthorityCause::HostLost,
                CleanupManifest::new(roots.clone(), 0xFAA2, 1),
                |_| panic!("burned source cannot replay"),
            )
            .err()
            .expect("replay rejected");
        assert_eq!(error.kind(), BeginAuthoritySettlementErrorKind::Stale);
        let trigger = engine
            .host_loss_trigger_for_unstarted_fallback_with_active(&task)
            .unwrap();
        let cleanup = engine
            .begin_failed_authority_settlement_for_cause_retaining(
                error.into_owner(),
                trigger,
                PreCommitAuthorityCause::HostLost,
                CleanupManifest::new(roots, 0xFAA3, 1),
                |_| {},
            )
            .unwrap();
        engine
            .complete_authority_cleanup(cleanup.complete(0xFAA4, 1), || {})
            .unwrap();
        assert_eq!(engine.history(), &history);
        assert_eq!(engine.active().kind(), ActivePresentationKind::None);
        assert!(
            matches!(engine.request(request).unwrap().status(), RequestStatus::Failed(failure) if failure.kind() == NavigationFailureKind::HostLost)
        );
        assert!(engine.action().is_none() && engine.snapshot().running_request().is_none());
        assert!(engine.inspect_report_identity(&task).is_err());
    }
}

#[test]
fn failed_authority_trigger_is_burned_on_rejection_and_cannot_replay() {
    let (mut engine, lease) = confirmed_nested_engine_with_lease();
    engine.push(RouteLocation::new("/items/1")).unwrap();
    engine.collect();
    let EngineAction::FrameTask(task) = engine.action().unwrap() else {
        panic!("failed terminal fixture requires one exact frame task")
    };
    let trigger = engine.failed_authority_trigger_for_task(&task).unwrap();
    let replay = trigger.testing_duplicate();
    let error = match engine.begin_failed_authority_settlement_retaining(
        lease,
        trigger,
        CleanupManifest::new(vec![task.frame().clone(), task.frame().clone()], 0xFA11, 2),
        |_| panic!("invalid manifest must reject before publication"),
    ) {
        Err(error) => error,
        Ok(_) => panic!("mismatched Core-frozen roots reject publication"),
    };
    assert_eq!(
        error.kind(),
        BeginAuthoritySettlementErrorKind::InvalidManifest
    );
    let returned_lease = error.into_owner();
    let replacement = engine.failed_authority_trigger_for_task(&task).unwrap();
    let replay_error = match engine.begin_failed_authority_settlement_retaining(
        returned_lease,
        replay,
        CleanupManifest::empty(),
        |_| panic!("burned trigger must not publish"),
    ) {
        Err(error) => error,
        Ok(_) => panic!("duplicate trigger is stale even after rejected publication"),
    };
    assert_eq!(
        replay_error.kind(),
        BeginAuthoritySettlementErrorKind::Stale
    );
    let returned_lease = replay_error.into_owner();
    let replacement_error = match engine.begin_failed_authority_settlement_retaining(
        returned_lease,
        replacement,
        CleanupManifest::new(vec![task.frame().clone(), task.frame().clone()], 0xFA12, 2),
        |_| panic!("invalid replacement manifest must not publish"),
    ) {
        Err(error) => error,
        Ok(_) => panic!("the fresh revision must remain live after stale replay rejection"),
    };
    assert_eq!(
        replacement_error.kind(),
        BeginAuthoritySettlementErrorKind::InvalidManifest
    );
    assert_eq!(engine.snapshot().availability(), &RouterAvailability::Ready);
}

#[test]
fn failed_authority_task_trigger_accepts_either_core_frozen_root_set() {
    for include_target in [false, true] {
        let (mut engine, lease) = confirmed_nested_engine_with_lease();
        engine.push(RouteLocation::new("/items/1")).unwrap();
        engine.collect();
        let EngineAction::FrameTask(task) = engine.action().unwrap() else {
            panic!("failed terminal fixture requires one exact frame task")
        };
        let trigger = engine.failed_authority_trigger_for_task(&task).unwrap();
        let manifest = if include_target {
            CleanupManifest::new(vec![task.frame().clone()], 0xFA12, 1)
        } else {
            CleanupManifest::empty()
        };
        let published = std::cell::Cell::new(false);

        if let Err(_) =
            engine.begin_failed_authority_settlement_retaining(lease, trigger, manifest, |_| {
                published.set(true)
            })
        {
            panic!("either Core-frozen task root set is admissible");
        }

        assert!(published.get());
        assert_eq!(
            engine.snapshot().availability(),
            &RouterAvailability::RecoveringAuthority
        );
    }
}

#[test]
fn failed_authority_task_target_logical_root_allows_zero_physical_obligations() {
    let (mut engine, lease) = confirmed_nested_engine_with_lease();
    engine.push(RouteLocation::new("/items/1")).unwrap();
    engine.collect();
    let EngineAction::FrameTask(task) = engine.action().unwrap() else {
        panic!("failed terminal fixture requires one exact frame task")
    };
    let trigger = engine.failed_authority_trigger_for_task(&task).unwrap();
    let authority_mutation_ran = std::cell::Cell::new(false);
    let cleanup = engine
        .begin_failed_authority_settlement_retaining(
            lease,
            trigger,
            CleanupManifest::new(vec![task.frame().clone()], 0xFA13, 0),
            |_| authority_mutation_ran.set(true),
        )
        .expect("exact logical roots are independent of physical obligation count");

    assert!(authority_mutation_ran.get());
    assert_eq!(cleanup.obligation_count(), 0);
    assert_eq!(
        engine.snapshot().availability(),
        &RouterAvailability::RecoveringAuthority
    );
}

#[test]
fn failed_authority_cleanup_trigger_does_not_replace_the_terminal_owner() {
    let (mut engine, lease) = confirmed_nested_engine_with_lease();
    let mount = pending_mount_request(&mut engine);
    let cleanup = engine
        .reject_mount(mount, MountRejectionKind::MissingOutlet)
        .unwrap();
    let roots = cleanup.logical_roots().to_vec();
    let trigger = engine
        .failed_authority_trigger_for_cleanup(&cleanup)
        .unwrap();
    let error = match engine.begin_failed_authority_settlement_retaining(
        lease,
        trigger,
        CleanupManifest::new(Vec::new(), 0xFA14, 1),
        |_| panic!("invalid cleanup roots must not publish"),
    ) {
        Err(error) => error,
        Ok(_) => panic!("the failed cleanup trigger freezes its exact logical roots"),
    };
    assert_eq!(
        error.kind(),
        BeginAuthoritySettlementErrorKind::InvalidManifest
    );

    assert!(matches!(
        engine.prepare_failure_cleanup_retaining(cleanup, CleanupManifest::new(roots, 0xFA15, 1),),
        FailureCleanupPrepareOutcome::Prepared(_)
    ));
}

#[test]
fn failed_authority_registration_trigger_does_not_replace_the_terminal_owner() {
    let (mut engine, lease) = confirmed_nested_engine_with_lease();
    let (request, parent, _, permit, _) =
        pending_mount_registration(&mut engine, "/items/1", 0xFA16);
    let mut foreign = confirmed_nested_engine();
    let (_, _, _, _, foreign_proof) = pending_mount_registration(&mut foreign, "/items/1", 0xFA16);
    let registration = match engine.begin_mount_registration(permit, &foreign_proof) {
        Err(error) => error,
        Ok(_) => panic!("foreign proof must retain the exact registration permit"),
    };
    let trigger = engine
        .failed_authority_trigger_for_registration_begin(&registration)
        .unwrap();
    let settlement = match engine.begin_failed_authority_settlement_retaining(
        lease,
        trigger,
        CleanupManifest::new(Vec::new(), 0xFA17, 1),
        |_| panic!("invalid registration roots must not publish"),
    ) {
        Err(error) => error,
        Ok(_) => panic!("registration trigger freezes current applied roots"),
    };
    assert_eq!(
        settlement.kind(),
        BeginAuthoritySettlementErrorKind::InvalidManifest
    );

    let cleanup = registration
        .reject(&mut engine)
        .expect("the caller still owns the consumable registration terminal");
    assert_eq!(cleanup.request(), request);
    assert_eq!(cleanup.logical_roots(), &[parent]);
}

fn pending_mount_request(engine: &mut RouterEngine) -> MountRequest {
    engine.push(RouteLocation::new("/items/1")).unwrap();
    engine.collect();
    let EngineAction::FrameTask(parent) = engine.action().unwrap() else {
        panic!("parent frame task expected")
    };
    engine
        .report_applied_with_outlets(parent, vec![RouteSlotKey::default()])
        .unwrap();
    let EngineAction::MountRequest(request) = engine.action().unwrap() else {
        panic!("mount request expected")
    };
    request
}

#[test]
fn reconciliation_projection_view_is_read_only_and_slot_aware() {
    let mut engine = confirmed_nested_engine();
    engine.push(RouteLocation::new("/items/1")).unwrap();
    engine.collect();
    let EngineAction::FrameTask(task) = engine.action().unwrap() else {
        panic!("first reconciliation action must be a frame task")
    };

    let mut foreign = confirmed_nested_engine();
    foreign.push(RouteLocation::new("/items/1")).unwrap();
    foreign.collect();
    let EngineAction::FrameTask(foreign_task) = foreign.action().unwrap() else {
        panic!("foreign reconciliation action must be a frame task")
    };
    assert!(matches!(
        engine.reconciliation_projection_for_task(&foreign_task),
        Err(IntegrationError::Stale)
    ));

    let projection = engine
        .reconciliation_projection_for_task(&task)
        .expect("exact running task borrows one sealed projection");
    assert_eq!(projection.preserved().len(), 0);
    assert_eq!(projection.leaving().len(), 0);
    let entering = projection.entering().collect::<Vec<_>>();
    assert_eq!(entering.len(), 2);
    assert!(matches!(
        entering[0].slot(),
        ReconciliationEnteringSlotKind::Existing(_)
    ));
    assert_eq!(entering[1].slot(), ReconciliationEnteringSlotKind::MountNew);
    let slots = projection.child_slots().collect::<Vec<_>>();
    assert_eq!(slots.len(), 1);
    assert_eq!(slots[0].kind(), ReconciliationChildSlotRoleKind::MountNew);
    assert!(slots[0].binding().is_none());
}

#[test]
fn equivalent_commit_borrows_the_same_sealed_reconciliation_projection() {
    let mut engine = confirmed_engine();
    settle_push(&mut engine, RouteLocation::new("/"));
    engine.push(RouteLocation::new("/")).unwrap();
    engine.collect();
    let EngineAction::Commit(ticket) = engine.action().unwrap() else {
        panic!("equivalent push must issue a commit ticket")
    };

    let projection = engine
        .reconciliation_projection_for_commit(&ticket)
        .expect("exact commit ticket borrows the current projection");
    assert_eq!(projection.preserved().len(), 1);
    assert_eq!(projection.entering().len(), 0);
    assert_eq!(projection.leaving().len(), 0);
}

#[test]
fn test_support_mount_target_replacement_changes_only_the_detached_task() {
    let mut engine = confirmed_engine();
    engine.push(RouteLocation::new("/")).unwrap();
    engine.collect();
    let EngineAction::FrameTask(mut task) = engine.action().unwrap() else {
        panic!("first engine must issue one root task")
    };
    let identity = task.report_identity();
    let engine_before = engine.snapshot();

    let mut foreign = confirmed_engine();
    foreign.push(RouteLocation::new("/")).unwrap();
    foreign.collect();
    let EngineAction::FrameTask(foreign_task) = foreign.action().unwrap() else {
        panic!("foreign engine must issue one root task")
    };
    let FrameMountTarget::TopSlot { host, slot } = foreign_task.mount_target() else {
        panic!("root task must target a top slot")
    };

    assert!(task.testing_replace_top_slot_mount_target(host.clone(), slot));

    assert!(task.report_identity() == identity);
    assert_eq!(
        task.mount_target(),
        FrameMountTarget::TopSlot { host, slot }
    );
    assert_eq!(engine.snapshot(), engine_before);
    assert_eq!(engine.inspect_report_identity(&task), Ok(()));
}

#[test]
fn test_support_top_slot_replacement_rejects_nested_task_without_mutation() {
    let mut engine = confirmed_nested_engine();
    let (_, _, _, permit, proof) = pending_mount_registration(&mut engine, "/items/1", 307);
    engine
        .begin_mount_registration(permit, &proof)
        .unwrap()
        .complete(309);
    let EngineAction::FrameTask(mut task) = engine.action().unwrap() else {
        panic!("completed registration must issue the child task")
    };
    let target_before = task.mount_target();
    assert!(matches!(
        target_before,
        FrameMountTarget::ChildOutlet { .. }
    ));
    let identity_before = task.report_identity();
    let engine_before = engine.snapshot();

    let mut foreign = confirmed_engine();
    foreign.push(RouteLocation::new("/")).unwrap();
    foreign.collect();
    let EngineAction::FrameTask(foreign_task) = foreign.action().unwrap() else {
        panic!("foreign engine must issue one root task")
    };
    let FrameMountTarget::TopSlot { host, slot } = foreign_task.mount_target() else {
        panic!("root task must target a top slot")
    };

    assert!(!task.testing_replace_top_slot_mount_target(host, slot));

    assert!(task.report_identity() == identity_before);
    assert_eq!(task.mount_target(), target_before);
    assert_eq!(engine.snapshot(), engine_before);
    assert_eq!(engine.inspect_report_identity(&task), Ok(()));
}

fn pending_nested_receipt(engine: &mut RouterEngine, digest: u64) -> MountReceiptAttestation {
    engine.push(RouteLocation::new("/items/1")).unwrap();
    engine.collect();
    let EngineAction::FrameTask(parent) = engine.action().unwrap() else {
        panic!("parent frame task expected")
    };
    engine
        .report_applied_with_outlets(parent, vec![RouteSlotKey::default()])
        .unwrap();
    let EngineAction::MountRequest(mount) = engine.action().unwrap() else {
        panic!("mount request expected")
    };
    engine.resolve_mount(mount).unwrap().attest_receipt(digest)
}

fn pending_mount_registration(
    engine: &mut RouterEngine,
    location: &str,
    digest: u64,
) -> (
    NavigationRequestId,
    RouteFrameVersion,
    RouteSlotId,
    MountRegistrationPermit,
    MountReceiptProof,
) {
    let request = engine.push(RouteLocation::new(location)).unwrap();
    engine.collect();
    let (parent_frame, mount) = match engine.action().unwrap() {
        EngineAction::FrameTask(parent) => {
            let parent_frame = parent.frame().clone();
            engine
                .report_applied_with_outlets(parent, vec![RouteSlotKey::default()])
                .unwrap();
            let EngineAction::MountRequest(mount) = engine.action().unwrap() else {
                panic!("mount request expected")
            };
            (parent_frame, mount)
        }
        EngineAction::MountRequest(mount) => (mount.parent().clone(), mount),
        _ => panic!("parent task or direct mount request expected"),
    };
    let grant = engine.resolve_mount(mount).unwrap();
    let slot = grant.slot();
    let (receipt, proof) = grant.attest_receipt_with_proof(digest);
    let permit = engine.accept_mount_receipt(receipt).unwrap();
    (request, parent_frame, slot, permit, proof)
}

#[test]
fn mount_registration_cross_router_proof_is_foreign_and_zero_write() {
    let mut receiver = confirmed_nested_engine();
    let (request, parent, receiver_slot, receiver_permit, _) =
        pending_mount_registration(&mut receiver, "/items/1", 311);
    let mut source = confirmed_nested_engine();
    let (_, _, source_slot, _, source_proof) =
        pending_mount_registration(&mut source, "/items/1", 311);
    assert_eq!(receiver_slot, source_slot);
    let before = receiver.inner.testing_snapshot();

    let error = match receiver.begin_mount_registration(receiver_permit, &source_proof) {
        Ok(_) => panic!("cross-router proof must not open a registration session"),
        Err(error) => error,
    };

    assert_eq!(error.kind(), IntegrationError::ForeignRouter);
    assert_eq!(receiver.inner.testing_snapshot(), before);
    let failure = error.reject(&mut receiver).unwrap();
    assert_eq!(failure.request(), request);
    assert_eq!(failure.logical_roots(), &[parent]);
}

#[test]
fn mount_registration_old_same_router_proof_is_stale_and_zero_write() {
    let mut engine = confirmed_nested_engine();
    let (_, _, _, permit, old_proof) = pending_mount_registration(&mut engine, "/items/1", 313);
    engine
        .begin_mount_registration(permit, &old_proof)
        .unwrap()
        .complete(317);
    let EngineAction::FrameTask(child) = engine.action().unwrap() else {
        panic!("completed registration must issue the child task")
    };
    engine
        .report_applied_with_outlets(child, Vec::new())
        .unwrap();
    let EngineAction::Commit(ticket) = engine.action().unwrap() else {
        panic!("completed child must yield one commit")
    };
    let prepared = engine
        .prepare_commit(&ticket, CleanupManifest::empty())
        .unwrap();
    let cleanup = prepared.cleanup().clone();
    let validated = engine.validate_publication(prepared).unwrap();
    validated.publish(|| {});
    engine.complete_cleanup(cleanup.complete_empty()).unwrap();

    let (request, _parent, _, permit, _) = pending_mount_registration(&mut engine, "/side/2", 313);
    let before = engine.inner.testing_snapshot();
    let error = match engine.begin_mount_registration(permit, &old_proof) {
        Ok(_) => panic!("an old same-router proof must not open a registration session"),
        Err(error) => error,
    };

    assert_eq!(error.kind(), IntegrationError::Stale);
    assert_eq!(engine.inner.testing_snapshot(), before);
    let failure = error.reject(&mut engine).unwrap();
    assert_eq!(failure.request(), request);
    assert!(failure.logical_roots().is_empty());
}

#[test]
fn mount_registration_session_withholds_child_until_completion() {
    let mut engine = confirmed_nested_engine();
    let (_, _, slot, permit, proof) = pending_mount_registration(&mut engine, "/items/1", 319);
    assert!(engine.action().is_none());
    let session = engine.begin_mount_registration(permit, &proof).unwrap();

    assert_eq!(session.slot(), slot);
    session.complete(321);

    let EngineAction::FrameTask(child) = engine.action().unwrap() else {
        panic!("only completed registration may issue the child task")
    };
    assert!(matches!(
        child.mount_target(),
        FrameMountTarget::ChildOutlet { .. }
    ));
}

#[test]
fn mount_registration_context_drift_returns_linear_rejection_capability() {
    let mut engine = confirmed_nested_engine();
    let (request, parent, _, permit, proof) =
        pending_mount_registration(&mut engine, "/items/1", 327);
    engine
        .inner
        .testing_set_mount_registration_context_live(false);
    let before = engine.inner.testing_snapshot();

    let error = match engine.begin_mount_registration(permit, &proof) {
        Ok(_) => panic!("drifted engine context must not open a registration session"),
        Err(error) => error,
    };

    assert_eq!(error.kind(), IntegrationError::Invalid);
    assert_eq!(engine.inner.testing_snapshot(), before);
    engine
        .inner
        .testing_set_mount_registration_context_live(true);
    let failure = error.reject(&mut engine).unwrap();
    assert_eq!(failure.request(), request);
    assert_eq!(failure.logical_roots(), &[parent]);
}

#[test]
fn mount_registration_session_rejects_with_exact_failure_cleanup() {
    let mut engine = confirmed_nested_engine();
    let (request, parent, slot, permit, proof) =
        pending_mount_registration(&mut engine, "/items/1", 323);
    let session = engine.begin_mount_registration(permit, &proof).unwrap();
    assert_eq!(session.slot(), slot);

    let failure = session.reject();

    assert_eq!(failure.request(), request);
    assert_eq!(failure.logical_roots(), &[parent]);
}

fn pending_nested_completion(
    engine: &mut RouterEngine,
    receipt_digest: u64,
    registration_digest: u64,
) -> MountRegistrationCompletion {
    let receipt = pending_nested_receipt(engine, receipt_digest);
    engine
        .accept_mount_receipt(receipt)
        .unwrap()
        .complete(registration_digest)
}

#[test]
fn nested_integration_requires_outlet_report_and_registration_completion() {
    let mut engine = confirmed_nested_engine();
    let request = engine.push(RouteLocation::new("/items/1")).unwrap();
    engine.collect();
    let EngineAction::FrameTask(parent) = engine.action().unwrap() else {
        panic!("parent frame task expected")
    };
    let parent_sequence = parent.view_request_sequence();
    let parent_frame = parent.frame().clone();
    engine
        .report_applied_with_outlets(parent, vec![RouteSlotKey::default()])
        .unwrap();

    let EngineAction::MountRequest(mount) = engine.action().unwrap() else {
        panic!("parent report must yield a mount request")
    };
    assert_eq!(mount.request(), request);
    assert_eq!(mount.parent(), &parent_frame);
    assert!(mount.outlet().is_default());
    let grant = engine.resolve_mount(mount).unwrap();
    let receipt = grant.attest_receipt(101);
    let permit = engine.accept_mount_receipt(receipt).unwrap();
    assert!(engine.action().is_none());
    let completion = permit.complete(103);
    assert!(engine.action().is_none());
    engine.complete_mount_registration(completion).unwrap();

    let EngineAction::FrameTask(child) = engine.action().unwrap() else {
        panic!("registration completion must yield the child frame task")
    };
    assert_ne!(child.view_request_sequence(), parent_sequence);
    assert!(matches!(
        child.mount_target(),
        FrameMountTarget::ChildOutlet { .. }
    ));
    engine
        .report_applied_with_outlets(child, Vec::new())
        .unwrap();
    assert!(matches!(engine.action(), Some(EngineAction::Commit(_))));
}

#[test]
fn expected_child_outlet_query_is_exact_and_read_only_for_foreign_and_stale_tasks() {
    let mut receiver = confirmed_nested_engine();
    receiver.push(RouteLocation::new("/items/1")).unwrap();
    receiver.collect();
    let EngineAction::FrameTask(parent) = receiver.action().unwrap() else {
        panic!("parent frame task expected")
    };
    let stale_parent = FrameTask {
        inner: parent.inner.testing_duplicate(),
    };
    let before_exact = receiver.inner.testing_snapshot();
    assert_eq!(
        receiver.expected_child_outlet(&parent),
        Ok(Some(RouteSlotKey::default()))
    );
    assert_eq!(receiver.inner.testing_snapshot(), before_exact);

    let mut foreign = confirmed_nested_engine();
    foreign.push(RouteLocation::new("/items/1")).unwrap();
    foreign.collect();
    let EngineAction::FrameTask(foreign_parent) = foreign.action().unwrap() else {
        panic!("foreign parent frame task expected")
    };
    assert_eq!(parent.frame().slot(), foreign_parent.frame().slot());
    let before_foreign = receiver.inner.testing_snapshot();
    assert_eq!(
        receiver.expected_child_outlet(&foreign_parent),
        Err(IntegrationError::Invalid)
    );
    assert_eq!(receiver.inner.testing_snapshot(), before_foreign);

    receiver
        .report_applied_with_outlets(parent, vec![RouteSlotKey::default()])
        .unwrap();
    let before_stale = receiver.inner.testing_snapshot();
    assert_eq!(
        receiver.expected_child_outlet(&stale_parent),
        Err(IntegrationError::Duplicate)
    );
    assert_eq!(receiver.inner.testing_snapshot(), before_stale);

    let EngineAction::MountRequest(mount) = receiver.action().unwrap() else {
        panic!("parent report must retain the mount request")
    };
    let receipt = receiver.resolve_mount(mount).unwrap().attest_receipt(401);
    let completion = receiver
        .accept_mount_receipt(receipt)
        .unwrap()
        .complete(409);
    receiver.complete_mount_registration(completion).unwrap();
    let EngineAction::FrameTask(child) = receiver.action().unwrap() else {
        panic!("completed mount must issue the leaf task")
    };
    let before_leaf = receiver.inner.testing_snapshot();
    assert_eq!(receiver.expected_child_outlet(&child), Ok(None));
    assert_eq!(receiver.inner.testing_snapshot(), before_leaf);
}

#[test]
fn report_identity_inspection_is_read_only_for_foreign_duplicate_and_stale_tasks() {
    let mut receiver = confirmed_nested_engine();
    receiver.push(RouteLocation::new("/items/1")).unwrap();
    receiver.collect();
    let EngineAction::FrameTask(parent) = receiver.action().unwrap() else {
        panic!("parent frame task expected")
    };
    let stale_parent = FrameTask {
        inner: parent.inner.testing_duplicate(),
    };
    let before_exact = receiver.inner.testing_snapshot();
    assert_eq!(receiver.inspect_report_identity(&parent), Ok(()));
    assert_eq!(receiver.inner.testing_snapshot(), before_exact);

    let mut foreign = confirmed_nested_engine();
    foreign.push(RouteLocation::new("/items/1")).unwrap();
    foreign.collect();
    let EngineAction::FrameTask(foreign_parent) = foreign.action().unwrap() else {
        panic!("foreign parent frame task expected")
    };
    let before_foreign = receiver.inner.testing_snapshot();
    assert_eq!(
        receiver.inspect_report_identity(&foreign_parent),
        Err(IntegrationError::Invalid)
    );
    assert_eq!(receiver.inner.testing_snapshot(), before_foreign);

    receiver
        .report_applied_with_outlets(parent, vec![RouteSlotKey::default()])
        .unwrap();
    let before_duplicate = receiver.inner.testing_snapshot();
    assert_eq!(
        receiver.inspect_report_identity(&stale_parent),
        Err(IntegrationError::Duplicate)
    );
    assert_eq!(receiver.inner.testing_snapshot(), before_duplicate);

    let EngineAction::MountRequest(mount) = receiver.action().unwrap() else {
        panic!("parent report must retain the mount request")
    };
    let receipt = receiver.resolve_mount(mount).unwrap().attest_receipt(421);
    let completion = receiver
        .accept_mount_receipt(receipt)
        .unwrap()
        .complete(431);
    receiver.complete_mount_registration(completion).unwrap();
    let EngineAction::FrameTask(_child) = receiver.action().unwrap() else {
        panic!("completed mount must issue the leaf task")
    };
    let before_stale = receiver.inner.testing_snapshot();
    assert_eq!(
        receiver.inspect_report_identity(&stale_parent),
        Err(IntegrationError::Stale)
    );
    assert_eq!(receiver.inner.testing_snapshot(), before_stale);
}

#[test]
fn pending_mount_reconciliation_borrows_without_consuming_the_engine_action() {
    let mut engine = confirmed_nested_engine();
    engine.push(RouteLocation::new("/items/1")).unwrap();
    engine.collect();
    assert!(matches!(
        engine.reconciliation_projection_for_pending_mount(),
        Err(IntegrationError::Stale)
    ));
    let EngineAction::FrameTask(parent) = engine.action().unwrap() else {
        panic!("parent task expected")
    };
    engine
        .report_applied_with_outlets(parent, vec![RouteSlotKey::default()])
        .unwrap();
    let before = engine.inner.testing_snapshot();
    let projection = engine
        .reconciliation_projection_for_pending_mount()
        .expect("the actual queued mount must expose reconciliation");
    assert_eq!(projection.entering().count(), 2);
    assert_eq!(engine.inner.testing_snapshot(), before);
    let EngineAction::MountRequest(request) = engine.action().unwrap() else {
        panic!("borrowing must leave the original mount action in Core")
    };
    assert!(matches!(
        engine.reconciliation_projection_for_pending_mount(),
        Err(IntegrationError::Stale)
    ));
    assert!(
        engine
            .reconciliation_projection_for_mount_request(&request)
            .is_ok()
    );
    assert!(engine.resolve_mount(request).is_ok());
}

#[test]
fn mount_request_validation_is_exact_and_read_only_for_foreign_and_stale_tokens() {
    fn pending_mount(engine: &mut RouterEngine) -> MountRequest {
        engine.push(RouteLocation::new("/items/1")).unwrap();
        engine.collect();
        let EngineAction::FrameTask(parent) = engine.action().unwrap() else {
            panic!("parent frame task expected")
        };
        engine
            .report_applied_with_outlets(parent, vec![RouteSlotKey::default()])
            .unwrap();
        let EngineAction::MountRequest(request) = engine.action().unwrap() else {
            panic!("mount request expected")
        };
        request
    }

    let mut receiver = confirmed_nested_engine();
    let exact = pending_mount(&mut receiver);
    let stale = MountRequest {
        inner: exact.inner.testing_duplicate(),
    };
    let before_exact = receiver.inner.testing_snapshot();
    assert_eq!(receiver.validate_mount_request(&exact), Ok(()));
    let projection = receiver
        .reconciliation_projection_for_mount_request(&exact)
        .expect("the pending mount borrows its exact reconciliation");
    assert_eq!(projection.entering().count(), 2);
    assert_eq!(projection.preserved().len(), 0);
    assert_eq!(receiver.inner.testing_snapshot(), before_exact);

    let mut foreign = confirmed_nested_engine();
    let foreign = pending_mount(&mut foreign);
    assert_eq!(exact.parent().slot(), foreign.parent().slot());
    let before_foreign = receiver.inner.testing_snapshot();
    assert_eq!(
        receiver.validate_mount_request(&foreign),
        Err(IntegrationError::ForeignRouter)
    );
    assert!(matches!(
        receiver.reconciliation_projection_for_mount_request(&foreign),
        Err(IntegrationError::ForeignRouter)
    ));
    assert_eq!(receiver.inner.testing_snapshot(), before_foreign);

    receiver.resolve_mount(exact).unwrap();
    let before_stale = receiver.inner.testing_snapshot();
    assert_eq!(
        receiver.validate_mount_request(&stale),
        Err(IntegrationError::Stale)
    );
    assert!(matches!(
        receiver.reconciliation_projection_for_mount_request(&stale),
        Err(IntegrationError::Stale)
    ));
    assert_eq!(receiver.inner.testing_snapshot(), before_stale);
}

#[test]
fn foreign_mount_resolution_returns_request_to_source_without_receiver_write() {
    let mut source = confirmed_nested_engine();
    let request = pending_mount_request(&mut source);
    let mut receiver = confirmed_nested_engine();
    let before = receiver.inner.testing_snapshot();

    let error = match receiver.resolve_mount(request) {
        Ok(_) => panic!("a foreign mount request must not resolve"),
        Err(error) => error,
    };

    assert_eq!(error.kind(), IntegrationError::ForeignRouter);
    let request = match error.into_owner() {
        ResolveMountOwner::Returned(request) => request,
        ResolveMountOwner::Consumed => {
            panic!("a foreign request cannot be consumed by the receiver")
        }
    };
    assert_eq!(receiver.inner.testing_snapshot(), before);
    assert!(source.resolve_mount(request).is_ok());
}

#[test]
fn exhausted_mount_resolution_transfers_request_to_failure_cleanup() {
    let mut engine = confirmed_nested_engine();
    let request = pending_mount_request(&mut engine);
    engine.inner.testing_exhaust_slot_counter();
    let request_id = request.request();

    let error = match engine.resolve_mount(request) {
        Ok(_) => panic!("an exhausted slot allocator must not issue a grant"),
        Err(error) => error,
    };

    assert_eq!(error.kind(), IntegrationError::Exhausted);
    assert!(matches!(error.into_owner(), ResolveMountOwner::Consumed));
    let Some(EngineAction::FailureCleanup(failure)) = engine.action() else {
        panic!("Core must transfer exhausted mount work to failure cleanup")
    };
    assert_eq!(failure.request(), request_id);
    assert_eq!(failure.failure().kind(), NavigationFailureKind::Mount);
}

#[test]
fn foreign_mount_rejection_returns_request_to_source_without_receiver_write() {
    let mut source = confirmed_nested_engine();
    let request = pending_mount_request(&mut source);
    let mut receiver = confirmed_nested_engine();
    let before = receiver.inner.testing_snapshot();

    let error = match receiver.reject_mount(request, MountRejectionKind::MissingOutlet) {
        Ok(_) => panic!("a foreign mount request must not reject receiver work"),
        Err(error) => error,
    };

    assert_eq!(error.kind(), IntegrationError::ForeignRouter);
    let request = error.into_owner();
    assert_eq!(receiver.inner.testing_snapshot(), before);
    assert!(
        source
            .reject_mount(request, MountRejectionKind::MissingOutlet)
            .is_ok()
    );
}

#[test]
fn foreign_mount_receipt_returns_attestation_to_source_without_receiver_write() {
    let mut source = confirmed_nested_engine();
    let receipt = pending_nested_receipt(&mut source, 439);
    let mut receiver = confirmed_nested_engine();
    let before = receiver.inner.testing_snapshot();

    let error = match receiver.accept_mount_receipt(receipt) {
        Ok(_) => panic!("a foreign receipt must not open receiver registration"),
        Err(error) => error,
    };

    assert_eq!(error.kind(), IntegrationError::ForeignRouter);
    let receipt = error.into_owner();
    assert_eq!(receiver.inner.testing_snapshot(), before);
    assert!(source.accept_mount_receipt(receipt).is_ok());
}

#[test]
fn returned_exact_mount_receipt_is_unique_grant_stage_rejection_authority() {
    let mut source = confirmed_nested_engine();
    let receipt = pending_nested_receipt(&mut source, 440);
    let replay = MountReceiptAttestation {
        inner: receipt.inner.clone(),
    };
    let mut receiver = confirmed_nested_engine();
    let error = match receiver.accept_mount_receipt(receipt) {
        Ok(_) => panic!("a foreign receipt must not open receiver registration"),
        Err(error) => error,
    };
    let receipt = error.into_owner();

    assert!(
        source
            .reject_mount_after_mutation(MountMutationArtifact::Receipt(receipt))
            .is_ok()
    );
    let settled = source.inner.testing_snapshot();
    let error = match source.reject_mount_after_mutation(MountMutationArtifact::Receipt(replay)) {
        Ok(_) => panic!("a consumed receipt must not reject twice"),
        Err(error) => error,
    };
    assert_eq!(error.kind(), IntegrationError::Stale);
    assert!(matches!(
        error.into_owner(),
        MountMutationArtifact::Receipt(_)
    ));
    assert_eq!(source.inner.testing_snapshot(), settled);
}

#[test]
fn foreign_mount_receipt_rejection_returns_artifact_without_receiver_write() {
    let mut source = confirmed_nested_engine();
    let receipt = pending_nested_receipt(&mut source, 441);
    let mut receiver = confirmed_nested_engine();
    let before = receiver.inner.testing_snapshot();

    let error = match receiver.reject_mount_after_mutation(MountMutationArtifact::Receipt(receipt))
    {
        Ok(_) => panic!("a foreign receipt must not reject receiver work"),
        Err(error) => error,
    };

    assert_eq!(error.kind(), IntegrationError::ForeignRouter);
    let artifact = error.into_owner();
    assert!(matches!(artifact, MountMutationArtifact::Receipt(_)));
    assert_eq!(receiver.inner.testing_snapshot(), before);
    assert!(source.reject_mount_after_mutation(artifact).is_ok());
}

#[test]
fn accepted_mount_receipt_cannot_reject_the_confirming_stage() {
    let mut engine = confirmed_nested_engine();
    let receipt = pending_nested_receipt(&mut engine, 442);
    let stale = MountReceiptAttestation {
        inner: receipt.inner.clone(),
    };
    let _permit = engine.accept_mount_receipt(receipt).unwrap();
    let before = engine.inner.testing_snapshot();

    let error = match engine.reject_mount_after_mutation(MountMutationArtifact::Receipt(stale)) {
        Ok(_) => panic!("an accepted receipt must not reject confirming work"),
        Err(error) => error,
    };

    assert_eq!(error.kind(), IntegrationError::Stale);
    assert!(matches!(
        error.into_owner(),
        MountMutationArtifact::Receipt(_)
    ));
    assert_eq!(engine.inner.testing_snapshot(), before);
}

#[test]
fn foreign_mount_grant_rejection_returns_artifact_to_source_without_receiver_write() {
    let mut source = confirmed_nested_engine();
    let request = pending_mount_request(&mut source);
    let grant = source.resolve_mount(request).unwrap();
    let mut receiver = confirmed_nested_engine();
    let before = receiver.inner.testing_snapshot();

    let error = match receiver.reject_mount_after_mutation(MountMutationArtifact::Grant(grant)) {
        Ok(_) => panic!("a foreign grant must not reject receiver work"),
        Err(error) => error,
    };

    assert_eq!(error.kind(), IntegrationError::ForeignRouter);
    let artifact = error.into_owner();
    assert_eq!(receiver.inner.testing_snapshot(), before);
    assert!(source.reject_mount_after_mutation(artifact).is_ok());
}

#[test]
fn foreign_mount_permit_rejection_returns_artifact_to_source_without_receiver_write() {
    let mut source = confirmed_nested_engine();
    let (_, _, _, permit, _) = pending_mount_registration(&mut source, "/items/1", 443);
    let mut receiver = confirmed_nested_engine();
    let before = receiver.inner.testing_snapshot();

    let error = match receiver
        .reject_mount_after_mutation(MountMutationArtifact::RegistrationPermit(permit))
    {
        Ok(_) => panic!("a foreign permit must not reject receiver work"),
        Err(error) => error,
    };

    assert_eq!(error.kind(), IntegrationError::ForeignRouter);
    let artifact = error.into_owner();
    assert_eq!(receiver.inner.testing_snapshot(), before);
    assert!(source.reject_mount_after_mutation(artifact).is_ok());
}

#[test]
fn foreign_mount_receipt_and_completion_are_stable_in_idle_and_terminal_receivers() {
    let mut idle_receipt_receiver = confirmed_nested_engine();
    let mut receipt_source = confirmed_nested_engine();
    let foreign_receipt = pending_nested_receipt(&mut receipt_source, 251);
    assert!(matches!(
        idle_receipt_receiver.accept_mount_receipt(foreign_receipt),
        Err(error) if error.kind() == IntegrationError::ForeignRouter
    ));

    let mut terminal_receipt_receiver = confirmed_nested_engine();
    settle_push(&mut terminal_receipt_receiver, RouteLocation::new("/"));
    let mut terminal_receipt_source = confirmed_nested_engine();
    let foreign_receipt = pending_nested_receipt(&mut terminal_receipt_source, 257);
    assert!(matches!(
        terminal_receipt_receiver.accept_mount_receipt(foreign_receipt),
        Err(error) if error.kind() == IntegrationError::ForeignRouter
    ));

    let mut idle_completion_receiver = confirmed_nested_engine();
    let mut completion_source = confirmed_nested_engine();
    let foreign_completion = pending_nested_completion(&mut completion_source, 263, 269);
    assert_eq!(
        idle_completion_receiver.complete_mount_registration(foreign_completion),
        Err(IntegrationError::ForeignRouter)
    );

    let mut terminal_completion_receiver = confirmed_nested_engine();
    settle_push(&mut terminal_completion_receiver, RouteLocation::new("/"));
    let mut terminal_completion_source = confirmed_nested_engine();
    let foreign_completion = pending_nested_completion(&mut terminal_completion_source, 271, 277);
    assert_eq!(
        terminal_completion_receiver.complete_mount_registration(foreign_completion),
        Err(IntegrationError::ForeignRouter)
    );
}

#[test]
fn consumed_mount_receipt_and_completion_replays_are_stale_without_fallback() {
    let mut engine = confirmed_nested_engine();
    let receipt = pending_nested_receipt(&mut engine, 281);
    let receipt_replay = MountReceiptAttestation {
        inner: receipt.inner.clone(),
    };
    let permit = engine.accept_mount_receipt(receipt).unwrap();
    let after_receipt = engine.snapshot();
    assert!(matches!(
        engine.accept_mount_receipt(receipt_replay),
        Err(error) if error.kind() == IntegrationError::Stale
    ));
    assert_eq!(engine.snapshot(), after_receipt);

    let completion = permit.complete(283);
    let completion_replay = MountRegistrationCompletion {
        inner: completion.inner.clone(),
    };
    engine.complete_mount_registration(completion).unwrap();
    let after_completion = engine.snapshot();
    assert_eq!(
        engine.complete_mount_registration(completion_replay),
        Err(IntegrationError::Stale)
    );
    assert_eq!(engine.snapshot(), after_completion);
    let EngineAction::FrameTask(child) = engine.action().unwrap() else {
        panic!("normal completion must keep the child frame path")
    };
    assert_ne!(child.frame().origin(), &FrameOrigin::RouterFallback);
}

#[test]
fn legacy_report_applied_reissues_nested_parent_without_lifecycle_change() {
    let mut engine = confirmed_nested_engine();
    engine.push(RouteLocation::new("/items/1")).unwrap();
    engine.collect();
    let EngineAction::FrameTask(parent) = engine.action().unwrap() else {
        panic!("parent frame task expected")
    };
    let exact = parent.report_identity();
    let before = engine.snapshot();

    assert!(matches!(
        engine.report_applied(parent),
        Err(IntegrationError::Invalid)
    ));
    assert_eq!(engine.snapshot(), before);
    let EngineAction::FrameTask(reissued) = engine.action().unwrap() else {
        panic!("legacy misuse must restore exactly one parent task")
    };
    assert!(reissued.report_identity() == exact);
}

#[test]
fn outlet_aware_missing_required_key_yields_mount_request_and_failure_cleanup() {
    let mut engine = confirmed_nested_engine();
    let request = engine.push(RouteLocation::new("/items/1")).unwrap();
    engine.collect();
    let EngineAction::FrameTask(parent) = engine.action().unwrap() else {
        panic!("parent frame task expected")
    };
    let parent_frame = parent.frame().clone();

    engine
        .report_applied_with_outlets(parent, Vec::new())
        .unwrap();

    let EngineAction::MountRequest(mount) = engine.action().unwrap() else {
        panic!("outlet-aware report still yields the matched mount request")
    };
    let failure = engine
        .reject_mount(mount, MountRejectionKind::MissingOutlet)
        .unwrap();
    assert_eq!(failure.request(), request);
    assert_eq!(failure.logical_roots(), &[parent_frame.clone()]);
    assert_eq!(failure.failure().kind(), NavigationFailureKind::Mount);
    assert_eq!(
        engine.request(request).unwrap().status(),
        &RequestStatus::Running(NavigationPhase::CleanupPending)
    );

    let cleanup = engine
        .prepare_failure_cleanup(failure, CleanupManifest::new(vec![parent_frame], 181, 1))
        .unwrap();
    assert_eq!(cleanup.manifest_digest(), 181);
    assert_eq!(cleanup.obligation_count(), 1);
    assert!(
        engine
            .request(request)
            .unwrap()
            .trace()
            .iter()
            .all(|event| { event.kind() != NavigationTraceEventKind::RequestTerminal })
    );
    engine.complete_cleanup(cleanup.complete(191, 1)).unwrap();
    assert_eq!(
        engine.request(request).unwrap().status(),
        &RequestStatus::Running(NavigationPhase::Recovering)
    );
    let Some(EngineAction::FrameTask(fallback)) = engine.action() else {
        panic!("missing required outlet cleanup must issue RouterFallback")
    };
    assert_eq!(fallback.request(), request);
    assert_eq!(fallback.frame().origin(), &FrameOrigin::RouterFallback);
    let record = engine.request(request).unwrap();
    let trace = record.trace();
    let settled = trace
        .iter()
        .rposition(|event| event.kind() == NavigationTraceEventKind::CleanupSettled)
        .unwrap();
    let fallback_issued = trace
        .iter()
        .rposition(|event| {
            event.kind() == NavigationTraceEventKind::FrameTaskIssued
                && event
                    .frame()
                    .is_some_and(|frame| frame.origin() == &FrameOrigin::RouterFallback)
        })
        .unwrap();
    assert!(settled < fallback_issued);
}

#[test]
fn registration_permit_is_the_only_post_receipt_rejection_capability() {
    let mut engine = confirmed_nested_engine();
    let request = engine.push(RouteLocation::new("/items/1")).unwrap();
    engine.collect();
    let EngineAction::FrameTask(parent) = engine.action().unwrap() else {
        panic!("parent frame task expected")
    };
    let parent_frame = parent.frame().clone();
    engine
        .report_applied_with_outlets(parent, vec![RouteSlotKey::default()])
        .unwrap();
    let EngineAction::MountRequest(mount) = engine.action().unwrap() else {
        panic!("mount request expected")
    };
    let grant = engine.resolve_mount(mount).unwrap();
    let receipt = grant.attest_receipt(193);
    let permit = engine.accept_mount_receipt(receipt).unwrap();

    let failure = engine
        .reject_mount_after_mutation(MountMutationArtifact::RegistrationPermit(permit))
        .unwrap();

    assert_eq!(failure.request(), request);
    assert_eq!(failure.logical_roots(), &[parent_frame.clone()]);
    let cleanup = engine
        .prepare_failure_cleanup(failure, CleanupManifest::new(vec![parent_frame], 197, 2))
        .unwrap();
    assert!(
        engine
            .request(request)
            .unwrap()
            .trace()
            .iter()
            .all(|event| event.kind() != NavigationTraceEventKind::RequestTerminal)
    );
    engine.complete_cleanup(cleanup.complete(199, 2)).unwrap();
    assert_eq!(
        engine.request(request).unwrap().status(),
        &RequestStatus::Running(NavigationPhase::Recovering)
    );
    let Some(EngineAction::FrameTask(fallback)) = engine.action() else {
        panic!("registration rejection cleanup must issue RouterFallback")
    };
    assert_eq!(fallback.request(), request);
    assert_eq!(fallback.frame().origin(), &FrameOrigin::RouterFallback);
    let record = engine.request(request).unwrap();
    let trace = record.trace();
    let settled = trace
        .iter()
        .rposition(|event| event.kind() == NavigationTraceEventKind::CleanupSettled)
        .unwrap();
    let fallback_issued = trace
        .iter()
        .rposition(|event| {
            event.kind() == NavigationTraceEventKind::FrameTaskIssued
                && event
                    .frame()
                    .is_some_and(|frame| frame.origin() == &FrameOrigin::RouterFallback)
        })
        .unwrap();
    assert!(settled < fallback_issued);
}

#[test]
fn foreign_failure_cleanup_request_is_rejected_before_receiver_mutation() {
    let mut source = confirmed_nested_engine();
    source.push(RouteLocation::new("/items/1")).unwrap();
    source.collect();
    let EngineAction::FrameTask(parent) = source.action().unwrap() else {
        panic!("parent task expected")
    };
    source
        .report_applied_with_outlets(parent, Vec::new())
        .unwrap();
    let EngineAction::MountRequest(mount) = source.action().unwrap() else {
        panic!("mount request expected")
    };
    let failure = source
        .reject_mount(mount, MountRejectionKind::MissingOutlet)
        .unwrap();
    let roots = failure.logical_roots().to_vec();

    let mut receiver = confirmed_nested_engine();
    let before = receiver.snapshot();
    assert!(matches!(
        receiver.prepare_failure_cleanup(failure, CleanupManifest::new(roots, 229, 1)),
        Err(IntegrationError::ForeignRouter)
    ));
    assert_eq!(receiver.snapshot(), before);
}

#[test]
fn retaining_failure_cleanup_returns_foreign_request_without_receiver_mutation() {
    let mut source = confirmed_nested_engine();
    source.push(RouteLocation::new("/items/1")).unwrap();
    source.collect();
    let EngineAction::FrameTask(parent) = source.action().unwrap() else {
        panic!("parent task expected")
    };
    source
        .report_applied_with_outlets(parent, Vec::new())
        .unwrap();
    let EngineAction::MountRequest(mount) = source.action().unwrap() else {
        panic!("mount request expected")
    };
    let failure = source
        .reject_mount(mount, MountRejectionKind::MissingOutlet)
        .unwrap();
    let request = failure.request();
    let roots = failure.logical_roots().to_vec();

    let mut receiver = confirmed_nested_engine();
    let before = receiver.snapshot();
    let mismatch = match receiver
        .prepare_failure_cleanup_retaining(failure, CleanupManifest::new(roots.clone(), 229, 1))
    {
        FailureCleanupPrepareOutcome::Mismatch(mismatch) => mismatch,
        FailureCleanupPrepareOutcome::Prepared(_) | FailureCleanupPrepareOutcome::Permanent(_) => {
            panic!("a foreign cleanup request must be retained as receiver mismatch")
        }
    };

    assert_eq!(mismatch.evidence.kind(), IntegrationError::ForeignRouter);
    let (retained, _) = mismatch.into_parts();
    assert_eq!(retained.request(), request);
    assert_eq!(retained.logical_roots(), roots);
    assert_eq!(receiver.snapshot(), before);
}

#[test]
fn prebound_failure_cleanup_physical_rejects_crossed_request_and_returns_exact_owners() {
    let mut source = confirmed_nested_engine();
    source.push(RouteLocation::new("/items/1")).unwrap();
    source.collect();
    let EngineAction::FrameTask(source_parent) = source.action().unwrap() else {
        panic!("source parent task expected")
    };
    source
        .report_applied_with_outlets(source_parent, Vec::new())
        .unwrap();
    let EngineAction::MountRequest(source_mount) = source.action().unwrap() else {
        panic!("source mount request expected")
    };
    let source_failure = source
        .reject_mount(source_mount, MountRejectionKind::MissingOutlet)
        .unwrap();
    let source_request = source_failure.request();
    let source_roots = source_failure.logical_roots().to_vec();
    let source_before = source.snapshot();
    let physical = Box::new(0xA5_u8);
    let physical_address = (&*physical as *const u8) as usize;
    let bound = source.bind_failure_cleanup_physical(
        &source_failure,
        CleanupManifest::new(source_roots, 0xC201, 1),
        physical,
    );
    assert_eq!(source.snapshot(), source_before);

    let mut receiver = confirmed_nested_engine();
    receiver.push(RouteLocation::new("/items/1")).unwrap();
    receiver.collect();
    let EngineAction::FrameTask(receiver_parent) = receiver.action().unwrap() else {
        panic!("receiver parent task expected")
    };
    receiver
        .report_applied_with_outlets(receiver_parent, Vec::new())
        .unwrap();
    let EngineAction::MountRequest(receiver_mount) = receiver.action().unwrap() else {
        panic!("receiver mount request expected")
    };
    let receiver_failure = receiver
        .reject_mount(receiver_mount, MountRejectionKind::MissingOutlet)
        .unwrap();
    let receiver_request = receiver_failure.request();
    let receiver_roots = receiver_failure.logical_roots().to_vec();
    let before = receiver.snapshot();

    let mismatch = match receiver.prepare_failure_cleanup_with_physical(
        receiver_failure,
        CleanupManifest::new(receiver_roots.clone(), 0xC202, 1),
        bound,
    ) {
        FailureCleanupPhysicalPrepareOutcome::Mismatch(mismatch) => mismatch,
        FailureCleanupPhysicalPrepareOutcome::Prepared(_)
        | FailureCleanupPhysicalPrepareOutcome::Permanent(_) => {
            panic!("a request-A physical binding must reject request B")
        }
    };
    assert_ne!(source_request, receiver_request);
    assert_eq!(mismatch.bound_request(), source_request);
    let (retained, evidence, physical) = mismatch.into_parts();
    assert_eq!(retained.request(), receiver_request);
    assert_eq!(retained.logical_roots(), receiver_roots);
    assert_eq!(evidence.kind(), IntegrationError::ForeignRouter);
    assert_eq!(physical.request(), source_request);
    assert_eq!(
        (&**physical.physical() as *const u8) as usize,
        physical_address
    );
    assert_eq!(receiver.snapshot(), before);
}

#[test]
fn retaining_failure_cleanup_returns_invalid_manifest_request_without_engine_mutation() {
    let mut engine = confirmed_nested_engine();
    engine.push(RouteLocation::new("/items/1")).unwrap();
    engine.collect();
    let EngineAction::FrameTask(parent) = engine.action().unwrap() else {
        panic!("parent task expected")
    };
    engine
        .report_applied_with_outlets(parent, Vec::new())
        .unwrap();
    let EngineAction::MountRequest(mount) = engine.action().unwrap() else {
        panic!("mount request expected")
    };
    let failure = engine
        .reject_mount(mount, MountRejectionKind::MissingOutlet)
        .unwrap();
    let request = failure.request();
    let roots = failure.logical_roots().to_vec();
    let before = engine.snapshot();

    let permanent = match engine
        .prepare_failure_cleanup_retaining(failure, CleanupManifest::new(Vec::new(), 237, 1))
    {
        FailureCleanupPrepareOutcome::Permanent(permanent) => permanent,
        FailureCleanupPrepareOutcome::Prepared(_) | FailureCleanupPrepareOutcome::Mismatch(_) => {
            panic!("a logical-root contradiction must be permanently classified")
        }
    };

    let PermanentFailureCleanup {
        request: retained,
        evidence,
    } = permanent;
    assert_eq!(retained.request(), request);
    assert_eq!(retained.logical_roots(), roots);
    assert_eq!(evidence.expected_logical_roots(), roots);
    assert!(evidence.observed_logical_roots().is_empty());
    assert_eq!(evidence.submitted_obligation_count(), 1);
    assert_eq!(engine.snapshot(), before);
}

#[test]
fn mount_wrappers_consume_only_sealed_grant_and_registration_permit_artifacts() {
    let mut ids = CoreIdAllocator::new().unwrap();
    let router = ids.allocate_router_identity().unwrap();
    let mut admission = HostAdmissionIssuer::new().unwrap();
    let host_token = admission.issue(router).unwrap();
    let host_grant = admission.grant(&host_token, &mut ids).unwrap();
    let host = admission.confirm(&host_grant).unwrap();
    let request = ids.allocate_request(router).unwrap();
    let transaction = ids.allocate_transaction().unwrap();
    let parent = RouteFrameVersion::new(
        router,
        host.version().host(),
        host.top_slot(),
        FrameOrigin::RouterFallback,
        ids.allocate_frame().unwrap(),
        RouteGeneration::initial(),
    );
    let outlet = crate::slot::RouteSlotKey::named("details").unwrap();
    let mut issuer = MountIssuer::new(router);
    let request_token = issuer
        .issue(
            &mut ids,
            host.version().clone(),
            request,
            transaction,
            parent.clone(),
            outlet.clone(),
        )
        .unwrap();
    let core_grant = issuer.grant(&request_token, &mut ids).unwrap();

    let grant = MountGrant::sealed(core_grant);
    let mut foreign_ids = CoreIdAllocator::new().unwrap();
    let foreign_parent = RouteFrameVersion::new(
        foreign_ids.allocate_router_identity().unwrap(),
        foreign_ids.allocate_host().unwrap(),
        foreign_ids.allocate_slot().unwrap(),
        FrameOrigin::RouterFallback,
        foreign_ids.allocate_frame().unwrap(),
        RouteGeneration::initial(),
    );
    assert_eq!(parent.router(), foreign_parent.router());
    assert_eq!(parent.host(), foreign_parent.host());
    assert!(mount_grant_matches_target(&grant, &parent, &outlet));
    assert!(!mount_grant_matches_target(
        &grant,
        &parent,
        &crate::slot::RouteSlotKey::named("other").unwrap()
    ));
    assert!(!mount_grant_matches_target(
        &grant,
        &foreign_parent,
        &outlet
    ));
    let slot = grant.slot();
    let receipt = grant.attest_receipt(67);
    let core_permit = issuer.accept_receipt(&receipt.inner).unwrap();
    let permit = MountRegistrationPermit::sealed(core_permit);
    assert_eq!(permit.slot(), slot);

    let completion = permit.complete(71);
    let confirmation = issuer.complete_registration(&completion.inner).unwrap();
    assert_eq!(confirmation.slot(), slot);
    assert!(confirmation.has_valid_binding());
}

#[test]
fn frame_router_match_uses_opaque_identity_not_raw_projection() {
    let mut first = CoreIdAllocator::new().unwrap();
    let first_router = first.allocate_router_identity().unwrap();
    let first_frame = RouteFrameVersion::new(
        first_router,
        first.allocate_host().unwrap(),
        first.allocate_slot().unwrap(),
        FrameOrigin::RouterFallback,
        first.allocate_frame().unwrap(),
        RouteGeneration::initial(),
    );
    let same_router_frame = RouteFrameVersion::new(
        first_router,
        first.allocate_host().unwrap(),
        first.allocate_slot().unwrap(),
        FrameOrigin::RouterFallback,
        first.allocate_frame().unwrap(),
        RouteGeneration::initial(),
    );
    let mut second = CoreIdAllocator::new().unwrap();
    let foreign_frame = RouteFrameVersion::new(
        second.allocate_router_identity().unwrap(),
        second.allocate_host().unwrap(),
        second.allocate_slot().unwrap(),
        FrameOrigin::RouterFallback,
        second.allocate_frame().unwrap(),
        RouteGeneration::initial(),
    );

    assert_eq!(first_frame.router(), foreign_frame.router());
    assert!(frame_versions_share_router(
        &first_frame,
        &same_router_frame
    ));
    assert!(!frame_versions_share_router(&first_frame, &foreign_frame));
}

#[test]
fn host_version_shares_router_with_frame_rejects_cross_world_raw_collision() {
    let mut first_ids = CoreIdAllocator::new().unwrap();
    let first_router = first_ids.allocate_router_identity().unwrap();
    let mut exact_admission = HostAdmissionIssuer::new().unwrap();
    let exact_token = exact_admission.issue(first_router).unwrap();
    let exact_grant = exact_admission.grant(&exact_token, &mut first_ids).unwrap();
    let exact_version = exact_grant.version().clone();
    let exact_frame = RouteFrameVersion::new(
        first_router,
        exact_version.host(),
        exact_grant.top_slot(),
        FrameOrigin::RouterFallback,
        first_ids.allocate_frame().unwrap(),
        RouteGeneration::initial(),
    );

    assert!(host_version_matches_frame(&exact_version, &exact_frame));
    assert!(host_version_shares_router_with_frame(
        &exact_version,
        &exact_frame
    ));

    let mut other_host_admission = HostAdmissionIssuer::new().unwrap();
    let other_host_token = other_host_admission.issue(first_router).unwrap();
    let other_host_grant = other_host_admission
        .grant(&other_host_token, &mut first_ids)
        .unwrap();
    let other_host_frame = RouteFrameVersion::new(
        first_router,
        other_host_grant.version().host(),
        other_host_grant.top_slot(),
        FrameOrigin::RouterFallback,
        first_ids.allocate_frame().unwrap(),
        RouteGeneration::initial(),
    );

    assert_eq!(
        exact_version.router_identity(),
        other_host_frame.router_identity()
    );
    assert_ne!(exact_version.host(), other_host_frame.host());
    assert!(!host_version_matches_frame(
        &exact_version,
        &other_host_frame
    ));

    let mut foreign_ids = CoreIdAllocator::new().unwrap();
    let foreign_router = foreign_ids.allocate_router_identity().unwrap();
    let mut foreign_admission = HostAdmissionIssuer::new().unwrap();
    let foreign_token = foreign_admission.issue(foreign_router).unwrap();
    let foreign_grant = foreign_admission
        .grant(&foreign_token, &mut foreign_ids)
        .unwrap();
    let foreign_version = foreign_grant.version().clone();

    assert_eq!(foreign_version.router().raw(), exact_frame.router().raw());
    assert_eq!(foreign_version.host().raw(), exact_frame.host().raw());
    assert_ne!(
        foreign_version.router_identity(),
        exact_frame.router_identity()
    );
    assert!(!host_version_matches_frame(&foreign_version, &exact_frame));
    assert!(!host_version_shares_router_with_frame(
        &foreign_version,
        &exact_frame
    ));
    assert!(host_version_shares_router_with_frame(
        &exact_version,
        &other_host_frame
    ));
}

fn ready_engine() -> (RouterEngine, HostGrant) {
    let view = RouteViewKey::new("root").unwrap();
    let fallback = RouteViewKey::new("fallback").unwrap();
    let mut engine = RouterEngine::install(tree(&view), fallback).unwrap();
    let token = engine.request_host_admission().unwrap();
    let grant = engine.grant_host_admission(&token).unwrap();
    (engine, grant)
}

fn confirmed_engine() -> RouterEngine {
    let (mut engine, grant) = ready_engine();
    engine.record_top_slot_registered(&grant).unwrap();
    engine.confirm_host(grant);
    engine
}

fn settle_push(engine: &mut RouterEngine, location: RouteLocation) -> NavigationRequestId {
    let request = engine.push(location).unwrap();
    engine.collect();
    let ticket = match engine.action().unwrap() {
        EngineAction::FrameTask(task) => engine.report_applied(task).unwrap(),
        EngineAction::MountRequest(_) => panic!("helper expects a depth-one route"),
        EngineAction::FailureCleanup(_) => {
            panic!("depth-one helper cannot hold nested failure cleanup")
        }
        EngineAction::Commit(ticket) => ticket,
        EngineAction::BackResolution(_) => {
            panic!("push helper cannot receive unresolved back resolution")
        }
    };
    let prepared = engine
        .prepare_commit(&ticket, CleanupManifest::empty())
        .unwrap();
    let cleanup = prepared.cleanup().clone();
    let validated = engine.validate_publication(prepared).unwrap();
    validated.publish(|| {});
    engine.complete_cleanup(cleanup.complete_empty()).unwrap();
    request
}

fn settle_changed_history_push(
    engine: &mut RouterEngine,
    location: RouteLocation,
) -> NavigationRequestId {
    let request = engine.push(location).unwrap();
    engine.collect();
    let EngineAction::FrameTask(task) = engine.action().unwrap() else {
        panic!("changed history location must issue one replacement frame task")
    };
    let ticket = engine.report_applied(task).unwrap();
    let logical_roots = engine
        .reconciliation_projection_for_commit(&ticket)
        .unwrap()
        .leaving()
        .map(|leaving| leaving.version().clone())
        .collect::<Vec<_>>();
    assert_eq!(
        logical_roots.len(),
        1,
        "the depth-one changed location has one real logical leaving root"
    );
    let manifest_digest = 0x4144_4d49_5353_494f;
    let obligation_count = logical_roots.len();
    let prepared = engine
        .prepare_commit(
            &ticket,
            CleanupManifest::new(logical_roots, manifest_digest, obligation_count),
        )
        .unwrap();
    let cleanup = prepared.cleanup().clone();
    assert_eq!(cleanup.manifest_digest(), manifest_digest);
    assert_eq!(cleanup.obligation_count(), obligation_count);
    let validated = engine.validate_publication(prepared).unwrap();
    validated.publish(|| {});
    engine
        .observe_cleanup_receipt(&cleanup, CleanupDisposition::Removed)
        .unwrap();
    engine
        .complete_cleanup(cleanup.complete(0x4144_4d49_5353_444f, obligation_count))
        .unwrap();
    request
}

#[derive(Clone, Copy)]
enum HistoryFixtureCommand {
    Push,
    Replace,
}

fn prepare_history_action(
    engine: &mut RouterEngine,
    mut first: Option<EngineAction>,
) -> PreparedCommit {
    loop {
        match first
            .take()
            .or_else(|| engine.action())
            .expect("real history action")
        {
            EngineAction::FrameTask(task) => {
                let outlets = engine
                    .expected_child_outlet(&task)
                    .unwrap()
                    .into_iter()
                    .collect();
                engine.report_applied_with_outlets(task, outlets).unwrap();
            }
            EngineAction::MountRequest(mount) => {
                let receipt = engine.resolve_mount(mount).unwrap().attest_receipt(0x61);
                let completion = engine.accept_mount_receipt(receipt).unwrap().complete(0x63);
                engine.complete_mount_registration(completion).unwrap();
            }
            EngineAction::Commit(ticket) => {
                let roots = match engine.reconciliation_projection_for_commit(&ticket) {
                    Ok(projection) => projection
                        .leaving()
                        .map(|frame| frame.version().clone())
                        .collect::<Vec<_>>(),
                    Err(_) => engine.active().frames().iter().rev().cloned().collect(),
                };
                let manifest = if roots.is_empty() {
                    CleanupManifest::empty()
                } else {
                    let count = roots.len();
                    CleanupManifest::new(roots, 0x6163, count)
                };
                return engine.prepare_commit(&ticket, manifest).unwrap();
            }
            EngineAction::FailureCleanup(_) | EngineAction::BackResolution(_) => {
                panic!("fixture expects a resolved successful presentation")
            }
        }
    }
}

fn prepare_history_command(
    engine: &mut RouterEngine,
    command: HistoryFixtureCommand,
    location: RouteLocation,
) -> PreparedCommit {
    match command {
        HistoryFixtureCommand::Push => engine.push(location).unwrap(),
        HistoryFixtureCommand::Replace => engine.replace(location).unwrap(),
    };
    engine.collect();
    prepare_history_action(engine, None)
}

fn publish_history_facts(
    engine: &mut RouterEngine,
    prepared: PreparedCommit,
) -> HistoryPublicationFacts {
    let facts = prepared.history_publication().clone();
    let cleanup = prepared.cleanup().clone();
    let count = cleanup.obligation_count();
    let validated = engine.validate_publication(prepared).unwrap();
    assert_eq!(validated.history_publication(), &facts);
    validated.publish(|| {});
    let completion = if count == 0 {
        cleanup.complete_empty()
    } else {
        cleanup.complete(0x6567, count)
    };
    engine.complete_cleanup(completion).unwrap();
    facts
}

#[test]
fn canonical_history_keys_distinguish_duplicate_urls_and_routers() {
    let mut engine = confirmed_engine();
    assert!(engine.canonical_history().entry_keys().is_empty());
    assert_eq!(engine.canonical_history().current_entry(), None);
    let prepared = prepare_history_command(
        &mut engine,
        HistoryFixtureCommand::Push,
        RouteLocation::new("/"),
    );
    assert_eq!(prepared.history_publication().source_entry(), None);
    assert!(prepared.history_publication().source_frames().is_empty());
    let first = publish_history_facts(&mut engine, prepared)
        .target_entry()
        .unwrap();
    let prepared = prepare_history_command(
        &mut engine,
        HistoryFixtureCommand::Push,
        RouteLocation::new("/"),
    );
    let second_facts = publish_history_facts(&mut engine, prepared);
    let second = second_facts.target_entry().unwrap();
    assert_ne!(first, second);
    assert_eq!(second_facts.source_entry(), Some(first));
    assert!(!second_facts.restores_back());
    assert_eq!(second_facts.surviving_entries(), &[first, second]);
    assert_eq!(engine.canonical_history().entry_keys(), &[first, second]);
    assert_eq!(engine.canonical_history().current_entry(), Some(second));
    assert_eq!(second_facts.source_frames(), second_facts.target_frames());

    let mut foreign = confirmed_engine();
    settle_push(&mut foreign, RouteLocation::new("/"));
    let foreign_key = foreign.canonical_history().current_entry().unwrap();
    assert_ne!(foreign_key, first);
    assert_ne!(foreign_key, second);
    let mut keys = std::collections::HashSet::new();
    keys.extend([first, second, foreign_key]);
    assert_eq!(keys.len(), 3);
}

#[test]
fn canonical_history_equivalent_replace_reclaims_old_entry_without_rebuilding_frames() {
    let mut engine = confirmed_engine();
    settle_push(&mut engine, RouteLocation::new("/"));
    let old = engine.canonical_history().current_entry().unwrap();
    let frames = engine.active().frames().to_vec();
    let prepared = prepare_history_command(
        &mut engine,
        HistoryFixtureCommand::Replace,
        RouteLocation::new("/"),
    );
    let facts = publish_history_facts(&mut engine, prepared);
    let replacement = facts.target_entry().unwrap();
    assert_eq!(facts.source_entry(), Some(old));
    assert_ne!(replacement, old);
    assert_eq!(facts.surviving_entries(), &[replacement]);
    assert_eq!(engine.canonical_history().entry_keys(), &[replacement]);
    assert_eq!(engine.active().frames(), frames);
    assert!(!facts.restores_back());
}

#[test]
fn canonical_history_back_reuses_entry_and_subsequent_push_truncates_forward_facts() {
    let mut engine = confirmed_engine();
    for _ in 0..3 {
        settle_push(&mut engine, RouteLocation::new("/"));
    }
    let keys = engine.canonical_history().entry_keys().to_vec();
    let owner = take_verified_back_target(&mut engine);
    let resume = match engine.resume_back_target_with_retirement(owner, || {}) {
        BackTargetCoreResumeOutcome::Resumed(BackTargetStart::Ready(resume)) => resume,
        _ => panic!("unchanged history resolves its real Back target"),
    };
    let (action, _history, _continuation) = resume.into_parts();
    let BackTargetResumeAction::Commit(ticket) = action else {
        panic!("equivalent Back reuses the active branch")
    };
    let prepared = prepare_history_action(&mut engine, Some(EngineAction::Commit(ticket)));
    let back = publish_history_facts(&mut engine, prepared);
    assert_eq!(back.source_entry(), Some(keys[2]));
    assert_eq!(back.target_entry(), Some(keys[1]));
    assert_eq!(back.surviving_entries(), keys);
    assert!(back.restores_back());
    assert_eq!(engine.canonical_history().current_entry(), Some(keys[1]));

    let prepared = prepare_history_command(
        &mut engine,
        HistoryFixtureCommand::Push,
        RouteLocation::new("/"),
    );
    let pushed = publish_history_facts(&mut engine, prepared);
    let new = pushed.target_entry().unwrap();
    assert_ne!(new, keys[2]);
    assert_eq!(pushed.surviving_entries(), &[keys[0], keys[1], new]);
    assert!(!pushed.surviving_entries().contains(&keys[2]));
    assert!(!pushed.restores_back());
}

#[test]
fn canonical_history_fallback_saves_only_normal_source_and_has_no_successful_target() {
    let mut engine = confirmed_engine();
    settle_push(&mut engine, RouteLocation::new("/"));
    let before = engine.canonical_history();
    let prepared = prepare_history_command(
        &mut engine,
        HistoryFixtureCommand::Push,
        RouteLocation::new("/missing"),
    );
    let fallback = publish_history_facts(&mut engine, prepared);
    assert_eq!(fallback.source_entry(), before.current_entry());
    assert_eq!(fallback.source_frames().len(), 1);
    assert_eq!(fallback.target_entry(), None);
    assert!(fallback.target_frames().is_empty());
    assert!(!fallback.restores_back());
    assert_eq!(fallback.surviving_entries(), before.entry_keys());
    assert_eq!(engine.canonical_history(), before);
    assert_eq!(engine.active().kind(), ActivePresentationKind::Error);

    let prepared = prepare_history_command(
        &mut engine,
        HistoryFixtureCommand::Push,
        RouteLocation::new("/"),
    );
    let from_error = publish_history_facts(&mut engine, prepared);
    assert_eq!(from_error.source_entry(), None);
    assert!(from_error.source_frames().is_empty());
    assert!(from_error.target_entry().is_some());
    assert_eq!(from_error.surviving_entries().len(), 2);
}

#[test]
fn canonical_history_failed_recovery_retains_normal_source_without_advancing_history() {
    let mut engine = confirmed_engine();
    settle_push(&mut engine, RouteLocation::new("/"));
    let before = engine.canonical_history();
    let active = engine.active().clone();
    let request = engine.push(RouteLocation::new("/missing")).unwrap();
    engine.collect();
    let EngineAction::FrameTask(fallback) = engine.action().unwrap() else {
        panic!("unmatched route issues real fallback")
    };
    let failure = engine
        .report_failed(fallback, ViewFailureKind::Build, "fallback failed")
        .unwrap()
        .unwrap();
    let cleanup = engine
        .prepare_failure_cleanup(failure, CleanupManifest::empty())
        .unwrap();
    engine.complete_cleanup(cleanup.complete_empty()).unwrap();
    assert!(matches!(
        engine.request(request).unwrap().status(),
        RequestStatus::Failed(_)
    ));
    assert_eq!(engine.canonical_history(), before);
    assert_eq!(engine.active(), &active);
    let prepared = prepare_history_command(
        &mut engine,
        HistoryFixtureCommand::Push,
        RouteLocation::new("/"),
    );
    assert_eq!(
        prepared.history_publication().source_entry(),
        before.current_entry()
    );
    publish_history_facts(&mut engine, prepared);
}

#[test]
fn canonical_history_abandoned_preparation_never_publishes_projected_entry() {
    let mut engine = confirmed_engine();
    settle_push(&mut engine, RouteLocation::new("/"));
    let before = engine.canonical_history();
    let prepared = prepare_history_command(
        &mut engine,
        HistoryFixtureCommand::Replace,
        RouteLocation::new("/"),
    );
    let replacement = prepared.history_publication().target_entry().unwrap();
    assert_ne!(Some(replacement), before.current_entry());
    assert_eq!(engine.canonical_history(), before);
    drop(prepared);
    assert_eq!(engine.canonical_history(), before);
}

#[test]
fn canonical_history_normal_frame_facts_bind_exact_route_and_preserved_parent() {
    let mut engine = confirmed_nested_engine();
    settle_nested_history_command(
        &mut engine,
        HistoryFixtureCommand::Push,
        RouteLocation::new("/items/1"),
    );
    let source_frames = engine.active().frames().to_vec();
    let prepared = prepare_history_command(
        &mut engine,
        HistoryFixtureCommand::Push,
        RouteLocation::new("/items/2"),
    );
    let facts = prepared.history_publication();
    assert_eq!(facts.source_frames().len(), 2);
    assert_eq!(facts.target_frames().len(), 2);
    for frame in &source_frames {
        assert_eq!(
            facts
                .source_frames()
                .iter()
                .filter(|fact| fact.frame() == frame)
                .count(),
            1
        );
    }
    let parent = facts
        .source_frames()
        .iter()
        .find(|fact| fact.frame() == &source_frames[0])
        .unwrap();
    let retained_parent = facts
        .target_frames()
        .iter()
        .find(|fact| fact.frame() == parent.frame())
        .unwrap();
    assert_eq!(
        retained_parent.segment_reuse_key(),
        parent.segment_reuse_key()
    );
    let old_leaf = facts
        .source_frames()
        .iter()
        .find(|fact| fact.frame() == &source_frames[1])
        .unwrap();
    let new_leaf = facts
        .target_frames()
        .iter()
        .find(|fact| fact.frame().origin() == old_leaf.frame().origin())
        .unwrap();
    assert_ne!(new_leaf.frame(), old_leaf.frame());
    assert_ne!(new_leaf.segment_reuse_key(), old_leaf.segment_reuse_key());
    publish_history_facts(&mut engine, prepared);
}

fn settle_nested_history_command(
    engine: &mut RouterEngine,
    command: HistoryFixtureCommand,
    location: RouteLocation,
) -> NavigationRequestId {
    let request = match command {
        HistoryFixtureCommand::Push => engine.push(location).unwrap(),
        HistoryFixtureCommand::Replace => engine.replace(location).unwrap(),
    };
    engine.collect();
    loop {
        match engine
            .action()
            .expect("a running nested fixture retains one real action")
        {
            EngineAction::FrameTask(task) => {
                let outlets = engine
                    .expected_child_outlet(&task)
                    .unwrap()
                    .into_iter()
                    .collect();
                engine.report_applied_with_outlets(task, outlets).unwrap();
            }
            EngineAction::MountRequest(mount) => {
                let receipt = engine.resolve_mount(mount).unwrap().attest_receipt(0x51);
                let completion = engine.accept_mount_receipt(receipt).unwrap().complete(0x53);
                engine.complete_mount_registration(completion).unwrap();
            }
            EngineAction::Commit(ticket) => {
                let logical_roots = engine
                    .reconciliation_projection_for_commit(&ticket)
                    .unwrap()
                    .leaving()
                    .map(|leaving| leaving.version().clone())
                    .collect::<Vec<_>>();
                let obligation_count = logical_roots.len();
                let manifest = if obligation_count == 0 {
                    CleanupManifest::empty()
                } else {
                    CleanupManifest::new(logical_roots, 0x4241_434b_4e45_5354, obligation_count)
                };
                let prepared = engine.prepare_commit(&ticket, manifest).unwrap();
                let cleanup = prepared.cleanup().clone();
                let validated = engine.validate_publication(prepared).unwrap();
                validated.publish(|| {});
                let completion = if obligation_count == 0 {
                    cleanup.complete_empty()
                } else {
                    cleanup.complete(0x4241_434b_444f_4e45, obligation_count)
                };
                engine.complete_cleanup(completion).unwrap();
                return request;
            }
            EngineAction::FailureCleanup(_) => {
                panic!("a successful nested history fixture cannot enter failure cleanup")
            }
            EngineAction::BackResolution(_) => {
                panic!("push and replace fixtures cannot produce Back resolution")
            }
        }
    }
}

fn nested_mount_back_fixture() -> RouterEngine {
    let mut engine = confirmed_back_target_nested_engine();
    settle_nested_history_command(
        &mut engine,
        HistoryFixtureCommand::Push,
        RouteLocation::new("/items/1"),
    );
    settle_nested_history_command(
        &mut engine,
        HistoryFixtureCommand::Push,
        RouteLocation::new("/"),
    );
    settle_nested_history_command(
        &mut engine,
        HistoryFixtureCommand::Replace,
        RouteLocation::new("/items"),
    );
    engine
}

fn nested_bound_mount_back_fixture() -> (RouterEngine, crate::ids::RouteId, RouteViewKey) {
    let (mut engine, items_route, items_error_view) = confirmed_back_target_bound_nested_engine();
    settle_nested_history_command(
        &mut engine,
        HistoryFixtureCommand::Push,
        RouteLocation::new("/items/1"),
    );
    settle_nested_history_command(
        &mut engine,
        HistoryFixtureCommand::Push,
        RouteLocation::new("/"),
    );
    settle_nested_history_command(
        &mut engine,
        HistoryFixtureCommand::Replace,
        RouteLocation::new("/items"),
    );
    (engine, items_route, items_error_view)
}

#[cfg(feature = "test-support")]
#[test]
fn back_core_allocator_failure_is_post_refreeze_private_zero_write() {
    use crate::test_support::{BackCapacityOrderEvent, issue_back_capacity_order_channels};

    for counter in TestingReservationCounter::ALL {
        let mut engine = confirmed_engine();
        let (observer, _issuer, core, _facade) = issue_back_capacity_order_channels();
        engine
            .prepare_back_capacity_core_producer_slot()
            .expect("each fresh engine has one vacant sealed Core producer slot")
            .install(core);
        settle_push(
            &mut engine,
            RouteLocation::new("/").with_fragment("back-target"),
        );
        settle_changed_history_push(
            &mut engine,
            RouteLocation::new("/").with_fragment("back-source"),
        );
        assert!(engine.snapshot().history().can_back());

        let world = engine
            .claim_history_admission_world()
            .expect("the fresh confirmed engine issues one exact world seal");
        let stamp = engine
            .history_admission_stamp(&world)
            .expect("the settled history publishes can_back=true");
        let admission = engine
            .prepare_back_admission(&world, &stamp)
            .expect("the exact live history verifies Back admission");

        engine.testing_exhaust_reservation_counter(counter);
        let before = engine.inner.testing_snapshot();
        let error = match engine.enqueue_back(admission) {
            Ok(_) => panic!("a real exhausted reservation counter cannot accept Back"),
            Err(error) => error,
        };

        assert_eq!(error, EnqueueBackErrorKind::Exhausted);
        assert_eq!(engine.inner.testing_snapshot(), before);
        assert_eq!(
            observer.snapshot().events(),
            &[
                (0, BackCapacityOrderEvent::CoreAllocatorAttempt),
                (1, BackCapacityOrderEvent::CoreAllocatorFailure),
            ]
        );
    }

    let mut stale = confirmed_engine();
    let (observer, _issuer, core, _facade) = issue_back_capacity_order_channels();
    stale
        .prepare_back_capacity_core_producer_slot()
        .expect("the separate fresh engine has one vacant sealed Core producer slot")
        .install(core);
    settle_push(
        &mut stale,
        RouteLocation::new("/").with_fragment("stale-back-target"),
    );
    settle_changed_history_push(
        &mut stale,
        RouteLocation::new("/").with_fragment("stale-back-source"),
    );
    assert!(stale.snapshot().history().can_back());
    let world = stale
        .claim_history_admission_world()
        .expect("the separate engine issues its exact world seal");
    let stamp = stale
        .history_admission_stamp(&world)
        .expect("the separate settled history publishes can_back=true");
    let admission = stale
        .prepare_back_admission(&world, &stamp)
        .expect("the exact pre-drift history verifies Back admission");

    settle_changed_history_push(
        &mut stale,
        RouteLocation::new("/").with_fragment("new-live-current"),
    );
    let before = stale.inner.testing_snapshot();
    let error = match stale.enqueue_back(admission) {
        Ok(_) => panic!("a stale Back admission token cannot reserve allocator capacity"),
        Err(error) => error,
    };

    assert_eq!(error, EnqueueBackErrorKind::AuthorityRecovering);
    assert_eq!(stale.inner.testing_snapshot(), before);
    assert!(observer.snapshot().events().is_empty());
}

#[test]
fn admission_stamp_cannot_authorize_or_reconstruct_target() {
    let mut engine = confirmed_engine();
    settle_push(&mut engine, RouteLocation::new("/").with_fragment("first"));
    settle_changed_history_push(
        &mut engine,
        RouteLocation::new("/").with_fragment("published-current"),
    );
    let published_preview = RouteLocation::new("/").with_fragment("first");
    let world = engine
        .claim_history_admission_world()
        .expect("an installed engine must issue one opaque world seal");
    let stamp = engine
        .history_admission_stamp(&world)
        .expect("published can_back=true must produce an admission-only stamp");

    settle_changed_history_push(
        &mut engine,
        RouteLocation::new("/").with_fragment("new-live-current"),
    );
    let expected_live_target = RouteLocation::new("/").with_fragment("published-current");
    let admission = engine
        .prepare_back_admission(&world, &stamp)
        .expect("a lagging same-provenance positive stamp still admits back");
    let accepted = engine
        .enqueue_back(admission)
        .expect("live history, not the stamp, reserves the back request");

    assert_eq!(
        engine.request(accepted.request()).unwrap().requested(),
        None
    );
    engine.collect();
    assert_eq!(
        engine.request(accepted.request()).unwrap().requested(),
        Some(&expected_live_target)
    );
    assert_ne!(expected_live_target, published_preview);
}

#[test]
fn back_resolution_evidence_classifies_current_record_and_foreign_engine() {
    let mut exact = confirmed_engine();
    settle_push(
        &mut exact,
        RouteLocation::new("/").with_fragment("back-target"),
    );
    settle_changed_history_push(
        &mut exact,
        RouteLocation::new("/").with_fragment("back-source"),
    );
    let world = exact
        .claim_history_admission_world()
        .expect("the exact engine issues one real world seal");
    let stamp = exact
        .history_admission_stamp(&world)
        .expect("the exact published history admits back");
    let admission = exact
        .prepare_back_admission(&world, &stamp)
        .expect("the exact live authority verifies admission");
    let _accepted = exact
        .enqueue_back(admission)
        .expect("the exact engine reserves one real back branch");

    exact.collect();
    let evidence = match exact.action() {
        Some(EngineAction::BackResolution(handoff)) => handoff.evidence(),
        Some(_) | None => panic!("the accepted request must yield resolution evidence"),
    };

    assert_eq!(
        exact.classify_back_resolution_evidence(&evidence),
        BackResolutionEvidenceClassification::Current
    );

    let foreign = confirmed_engine();
    assert_eq!(
        foreign.classify_back_resolution_evidence(&evidence),
        BackResolutionEvidenceClassification::Foreign
    );
}

#[test]
fn accepted_back_view_exact_lineage_rejects_cross_scope() {
    let mut exact = confirmed_engine();
    settle_push(
        &mut exact,
        RouteLocation::new("/").with_fragment("back-target"),
    );
    settle_changed_history_push(
        &mut exact,
        RouteLocation::new("/").with_fragment("back-source"),
    );
    let world = exact
        .claim_history_admission_world()
        .expect("the exact engine issues one real world seal");
    let stamp = exact
        .history_admission_stamp(&world)
        .expect("the exact published history admits back");
    let admission = exact
        .prepare_back_admission(&world, &stamp)
        .expect("the exact live authority verifies admission");
    let accepted = exact
        .enqueue_back(admission)
        .expect("the exact engine reserves one real back branch");
    let request = accepted.request();
    let (_, accepted) = accepted.into_parts();

    exact.collect();
    let Some(EngineAction::BackResolution(handoff)) = exact.action() else {
        panic!("the accepted request must yield its real raw resolution handoff")
    };
    let saved_evidence = handoff.evidence();
    assert_eq!(
        exact.classify_back_resolution_evidence(&saved_evidence),
        BackResolutionEvidenceClassification::Current
    );

    let mut foreign = confirmed_engine();
    let (accepted, handoff, mismatch_evidence) =
        match foreign.verify_back_resolution_handoff(accepted, handoff) {
            BackResolutionVerifyOutcome::Mismatch {
                accepted,
                handoff,
                evidence,
            } => (accepted, handoff, evidence),
            BackResolutionVerifyOutcome::Matched(_) => {
                panic!("a foreign engine must not verify accepted back lineage")
            }
        };
    assert_eq!(
        exact.classify_back_resolution_evidence(&saved_evidence),
        BackResolutionEvidenceClassification::Current
    );
    assert_eq!(
        exact.classify_back_resolution_evidence(&mismatch_evidence),
        BackResolutionEvidenceClassification::Foreign
    );
    assert_eq!(
        foreign.classify_back_resolution_evidence(&mismatch_evidence),
        BackResolutionEvidenceClassification::Foreign
    );

    let before = exact
        .inner
        .testing_snapshot()
        .without_back_resolution_state_for(request);
    match exact.verify_back_resolution_handoff(accepted, handoff) {
        BackResolutionVerifyOutcome::Matched(verified) => {
            let (_accepted, _verified_owner) = verified.into_parts();
        }
        BackResolutionVerifyOutcome::Mismatch { .. } => {
            panic!("the exact engine must verify the original accepted and raw owners")
        }
    }
    let after = exact
        .inner
        .testing_snapshot()
        .without_back_resolution_state_for(request);
    assert_eq!(after, before);
    assert_eq!(
        exact.classify_back_resolution_evidence(&saved_evidence),
        BackResolutionEvidenceClassification::ConsumedReplay
    );
}

fn take_verified_back_target(exact: &mut RouterEngine) -> VerifiedBackTargetExecutionOwner {
    let world = exact
        .claim_history_admission_world()
        .expect("the exact engine issues one real world seal");
    let stamp = exact
        .history_admission_stamp(&world)
        .expect("the exact published history admits back");
    let admission = exact
        .prepare_back_admission(&world, &stamp)
        .expect("the exact live authority verifies admission");
    let accepted = exact
        .enqueue_back(admission)
        .expect("the exact engine reserves one real back branch");
    let (_, accepted) = accepted.into_parts();

    exact.collect();
    let Some(EngineAction::BackResolution(handoff)) = exact.action() else {
        panic!("the accepted request must yield its real raw resolution handoff")
    };
    let verified = match exact.verify_back_resolution_handoff(accepted, handoff) {
        BackResolutionVerifyOutcome::Matched(verified) => verified,
        BackResolutionVerifyOutcome::Mismatch { .. } => {
            panic!("the exact engine must verify the accepted view and raw handoff")
        }
    };
    let (_, owner) = verified.into_parts();
    match owner {
        VerifiedBackResolutionOwnerHandoff::Target(owner) => owner,
        VerifiedBackResolutionOwnerHandoff::NoTarget(_) => {
            panic!("two published history entries must resolve one live predecessor")
        }
        VerifiedBackResolutionOwnerHandoff::Contradiction(_) => {
            panic!("an unchanged live predecessor must not contradict its accepted branch")
        }
    }
}

fn take_refrozen_back_no_target_candidate() -> (RouterEngine, VerifiedBackNoTargetCandidate) {
    take_refrozen_back_no_target_candidate_from(confirmed_engine())
}

fn take_refrozen_back_no_target_candidate_with_lease()
-> (RouterEngine, VerifiedBackNoTargetCandidate, HostLease) {
    let (mut engine, grant) = ready_engine();
    engine.record_top_slot_registered(&grant).unwrap();
    let lease = engine.confirm_host(grant);
    let (engine, candidate) = take_refrozen_back_no_target_candidate_from(engine);
    (engine, candidate, lease)
}

fn take_refrozen_back_no_target_candidate_from(
    engine: RouterEngine,
) -> (RouterEngine, VerifiedBackNoTargetCandidate) {
    let (engine, candidate, _world) =
        take_refrozen_back_no_target_candidate_from_with_world(engine);
    (engine, candidate)
}

fn take_refrozen_back_no_target_candidate_from_with_world(
    mut engine: RouterEngine,
) -> (
    RouterEngine,
    VerifiedBackNoTargetCandidate,
    HistoryAdmissionWorldSeal,
) {
    settle_push(
        &mut engine,
        RouteLocation::new("/").with_fragment("logical-zero-target"),
    );
    settle_changed_history_push(
        &mut engine,
        RouteLocation::new("/").with_fragment("logical-zero-source"),
    );
    let world = engine
        .claim_history_admission_world()
        .expect("the exact engine issues one real world seal");
    let stamp = engine
        .history_admission_stamp(&world)
        .expect("the two-entry history admits Back");
    let first_admission = engine
        .prepare_back_admission(&world, &stamp)
        .expect("the first Back exact-refreezes the live history");
    let second_admission = engine
        .prepare_back_admission(&world, &stamp)
        .expect("the second Back shares the same pre-publication source");
    let first_accepted = engine
        .enqueue_back(first_admission)
        .expect("the first live Back reserves one real branch");
    let second_accepted = engine
        .enqueue_back(second_admission)
        .expect("the second live Back reserves one real branch");

    engine.collect();
    let Some(EngineAction::BackResolution(first_handoff)) = engine.action() else {
        panic!("the first accepted Back must produce a real resolution handoff")
    };
    let (_first_request, first_view) = first_accepted.into_parts();
    let first_verified = match engine.verify_back_resolution_handoff(first_view, first_handoff) {
        BackResolutionVerifyOutcome::Matched(verified) => verified,
        BackResolutionVerifyOutcome::Mismatch { .. } => {
            panic!("the exact first Back lineage must verify")
        }
    };
    let (_first_view, first_owner) = first_verified.into_parts();
    let first_target = match first_owner {
        VerifiedBackResolutionOwnerHandoff::Target(owner) => owner,
        VerifiedBackResolutionOwnerHandoff::NoTarget(_)
        | VerifiedBackResolutionOwnerHandoff::Contradiction(_) => {
            panic!("the first Back from a two-entry history must resolve its predecessor")
        }
    };
    let first_resume = match engine.resume_back_target_with_retirement(first_target, || {}) {
        BackTargetCoreResumeOutcome::Resumed(BackTargetStart::Ready(resume)) => resume,
        BackTargetCoreResumeOutcome::Resumed(BackTargetStart::FailureCleanup(_)) => {
            panic!("the real predecessor must reach a normal target action")
        }
        BackTargetCoreResumeOutcome::Permanent(_)
        | BackTargetCoreResumeOutcome::Mismatch { .. } => {
            panic!("the exact first Back target must resume")
        }
    };
    let (action, _execution, _continuation) = first_resume.into_parts();
    let BackTargetResumeAction::FrameTask(task) = action else {
        panic!("the changed depth-one Back target must issue one real frame task")
    };
    let ticket = engine
        .report_applied(task)
        .expect("the resumed Back target must accept its real frame report");
    let logical_roots = engine
        .reconciliation_projection_for_commit(&ticket)
        .expect("the resumed Back target retains its exact reconciliation projection")
        .leaving()
        .map(|leaving| leaving.version().clone())
        .collect::<Vec<_>>();
    let obligation_count = logical_roots.len();
    let manifest = if obligation_count == 0 {
        CleanupManifest::empty()
    } else {
        CleanupManifest::new(logical_roots, 0x4c4f_4749_4341_4c30, obligation_count)
    };
    let prepared = engine
        .prepare_commit(&ticket, manifest)
        .expect("the resumed Back target prepares its real cleanup manifest");
    let cleanup = prepared.cleanup().clone();
    let validated = engine
        .validate_publication(prepared)
        .expect("the resumed Back target validates its real publication");
    validated.publish(|| {});
    if obligation_count != 0 {
        engine
            .observe_cleanup_receipt(&cleanup, CleanupDisposition::Removed)
            .expect("the resumed Back target records its real cleanup receipt");
    }
    let completion = if obligation_count == 0 {
        cleanup.complete_empty()
    } else {
        cleanup.complete(0x4c4f_4749_4341_4c31, obligation_count)
    };
    engine
        .complete_cleanup(completion)
        .expect("the resumed Back target settles before the queued no-target Back resolves");

    let Some(EngineAction::BackResolution(second_handoff)) = engine.action() else {
        panic!("the queued second Back must resolve after the first terminal")
    };
    let (_second_request, second_view) = second_accepted.into_parts();
    let second_verified = match engine.verify_back_resolution_handoff(second_view, second_handoff) {
        BackResolutionVerifyOutcome::Matched(verified) => verified,
        BackResolutionVerifyOutcome::Mismatch { .. } => {
            panic!("the exact second Back lineage must verify")
        }
    };
    let (_second_view, second_owner) = second_verified.into_parts();
    let candidate = match second_owner {
        VerifiedBackResolutionOwnerHandoff::NoTarget(candidate) => candidate,
        VerifiedBackResolutionOwnerHandoff::Target(_)
        | VerifiedBackResolutionOwnerHandoff::Contradiction(_) => {
            panic!("the second live Back at cursor zero must resolve NoTarget")
        }
    };
    let candidate = match engine.refreeze_back_no_target_source_with_transfer(candidate, || {}) {
        BackNoTargetSourceRefreezeOutcome::Unchanged(candidate) => candidate,
        BackNoTargetSourceRefreezeOutcome::Drift(_)
        | BackNoTargetSourceRefreezeOutcome::Mismatch { .. } => {
            panic!("the exact no-target source must refreeze before logical-zero approval")
        }
    };

    (engine, candidate, world)
}

fn take_accepted_back_no_target_authority() -> (
    RouterEngine,
    NavigationRequestId,
    HostLease,
    BackNoTargetAuthoritySettlementOwner,
) {
    let (mut engine, candidate, lease) = take_refrozen_back_no_target_candidate_with_lease();
    let request = candidate.evidence().request();
    let callback_calls = std::cell::Cell::new(0usize);
    let owner = match engine.accept_back_no_target_authority_lost_with_retirement(candidate, || {
        callback_calls.set(callback_calls.get() + 1)
    }) {
        BackNoTargetAuthorityCoreOutcome::Accepted(owner) => owner,
        BackNoTargetAuthorityCoreOutcome::Mismatch { .. } => {
            panic!("the exact no-target authority candidate must be accepted")
        }
    };
    assert_eq!(callback_calls.get(), 1);
    (engine, request, lease, owner)
}

fn exact_back_no_target_authority_begin_owner(
    engine: &RouterEngine,
    lease: HostLease,
    settlement: BackNoTargetAuthoritySettlementOwner,
    manifest_digest: u64,
) -> (BackNoTargetAuthorityBeginOwner, usize) {
    let obligation_count = engine.active().frames().len();
    let roots = engine.active().frames().iter().rev().cloned().collect();
    (
        BackNoTargetAuthorityBeginOwner::new(
            settlement,
            lease,
            BackNoTargetAuthorityManifest::new(CleanupManifest::new(
                roots,
                manifest_digest,
                obligation_count,
            )),
        ),
        obligation_count,
    )
}

fn begin_exact_back_no_target_authority() -> (
    RouterEngine,
    NavigationRequestId,
    BackNoTargetAuthorityCleanupBatchOwner,
    u64,
    usize,
) {
    let (mut engine, request, lease, settlement) = take_accepted_back_no_target_authority();
    let manifest_digest = 0x4155_5448_4e4f_5441;
    let (owner, obligation_count) =
        exact_back_no_target_authority_begin_owner(&engine, lease, settlement, manifest_digest);
    let installed = std::cell::RefCell::new(None);
    assert!(
        engine.inner.testing_back_no_target_authority_is_accepted(),
        "begin must start from the private Accepted state"
    );
    match engine.begin_back_no_target_authority_settlement(owner, |batch| {
        installed.replace(Some(batch));
    }) {
        BackNoTargetAuthorityBeginOutcome::Begun => {}
        BackNoTargetAuthorityBeginOutcome::ReceiverMismatch { .. }
        | BackNoTargetAuthorityBeginOutcome::Retryable { .. }
        | BackNoTargetAuthorityBeginOutcome::Permanent { .. } => {
            panic!("the exact begin owner must enter dedicated authority cleanup")
        }
    }
    assert!(engine.inner.testing_back_no_target_authority_is_cleanup());
    (
        engine,
        request,
        installed
            .into_inner()
            .expect("begin must hand its unique batch to ECS"),
        manifest_digest,
        obligation_count,
    )
}

#[test]
fn back_no_target_authority_accept_is_exact_and_installs_only_private_accepted() {
    let (mut exact, candidate, _lease) = take_refrozen_back_no_target_candidate_with_lease();
    let mut foreign = confirmed_engine();
    let exact_before = exact.snapshot();
    let foreign_before = foreign.snapshot();
    let foreign_calls = std::cell::Cell::new(0usize);
    let (candidate, mismatch) = match foreign
        .accept_back_no_target_authority_lost_with_retirement(candidate, || {
            foreign_calls.set(foreign_calls.get() + 1)
        }) {
        BackNoTargetAuthorityCoreOutcome::Mismatch {
            candidate,
            mismatch,
        } => (candidate, mismatch),
        BackNoTargetAuthorityCoreOutcome::Accepted(_) => {
            panic!("a foreign engine must not consume the candidate")
        }
    };
    assert_eq!(foreign_calls.get(), 0);
    assert!(matches!(
        mismatch.inner,
        CorePreparationReceiverMismatchProjection::LogicalZero { .. }
    ));
    assert_eq!(exact.snapshot(), exact_before);
    assert_eq!(foreign.snapshot(), foreign_before);

    let exact_calls = std::cell::Cell::new(0usize);
    let owner = match exact.accept_back_no_target_authority_lost_with_retirement(candidate, || {
        exact_calls.set(exact_calls.get() + 1)
    }) {
        BackNoTargetAuthorityCoreOutcome::Accepted(owner) => owner,
        BackNoTargetAuthorityCoreOutcome::Mismatch { .. } => {
            panic!("the returned candidate must remain exact for its own engine")
        }
    };
    assert_eq!(exact_calls.get(), 1);
    assert_eq!(exact.snapshot(), exact_before);
    assert!(exact.inner.testing_back_no_target_authority_is_accepted());
    drop(owner);
}

#[test]
fn back_no_target_authority_begin_foreign_receiver_returns_whole_owner() {
    let (mut exact, request, lease, settlement) = take_accepted_back_no_target_authority();
    let manifest_digest = 0x4155_5448_464f_5245;
    let (owner, obligation_count) =
        exact_back_no_target_authority_begin_owner(&exact, lease, settlement, manifest_digest);
    let mut foreign = confirmed_engine();
    let foreign_before = foreign.snapshot();
    let callback_calls = std::cell::Cell::new(0usize);

    let owner = match foreign.begin_back_no_target_authority_settlement(owner, |_| {
        callback_calls.set(callback_calls.get() + 1);
    }) {
        BackNoTargetAuthorityBeginOutcome::ReceiverMismatch { owner, mismatch } => {
            assert!(matches!(
                mismatch.inner,
                CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityBegin { .. }
            ));
            owner
        }
        BackNoTargetAuthorityBeginOutcome::Begun
        | BackNoTargetAuthorityBeginOutcome::Retryable { .. }
        | BackNoTargetAuthorityBeginOutcome::Permanent { .. } => {
            panic!("a foreign receiver must return the whole begin owner")
        }
    };

    assert_eq!(callback_calls.get(), 0);
    assert_eq!(foreign.snapshot(), foreign_before);
    assert!(exact.inner.testing_back_no_target_authority_is_accepted());
    assert_eq!(
        exact.request(request).unwrap().status(),
        &RequestStatus::Queued
    );

    let (settlement, lease, manifest) = owner.into_parts();
    assert_eq!(manifest.cleanup.manifest_digest, manifest_digest);
    assert_eq!(manifest.cleanup.obligation_count, obligation_count);
    let owner = BackNoTargetAuthorityBeginOwner::new(settlement, lease, manifest);
    let installed = std::cell::RefCell::new(None);
    assert!(matches!(
        exact.begin_back_no_target_authority_settlement(owner, |batch| {
            installed.replace(Some(batch));
        }),
        BackNoTargetAuthorityBeginOutcome::Begun
    ));
    let batch = installed.into_inner().unwrap();
    assert_eq!(batch.batch().manifest_digest(), manifest_digest);
    assert_eq!(batch.batch().obligation_count(), obligation_count);
}

#[test]
fn back_no_target_authority_host_retirement_rejection_returns_whole_owner() {
    let (mut engine, request, lease, settlement) = take_accepted_back_no_target_authority();
    let manifest_digest = 0x4155_5448_5245_5449;
    let (owner, obligation_count) =
        exact_back_no_target_authority_begin_owner(&engine, lease, settlement, manifest_digest);
    let snapshot_before = engine.snapshot();
    let owning_admission =
        std::mem::replace(&mut engine.admission, HostAdmissionIssuer::new().unwrap());
    let callback_calls = std::cell::Cell::new(0usize);

    let owner = match engine.begin_back_no_target_authority_settlement(owner, |_| {
        callback_calls.set(callback_calls.get() + 1);
    }) {
        BackNoTargetAuthorityBeginOutcome::Permanent { owner, evidence } => {
            assert_eq!(
                evidence,
                BackNoTargetAuthorityBeginPermanentEvidence::HostRetirementRejected
            );
            owner
        }
        BackNoTargetAuthorityBeginOutcome::Begun
        | BackNoTargetAuthorityBeginOutcome::ReceiverMismatch { .. }
        | BackNoTargetAuthorityBeginOutcome::Retryable { .. } => {
            panic!("the real non-owning issuer must reject exact host retirement")
        }
    };

    assert_eq!(callback_calls.get(), 0);
    assert_eq!(engine.snapshot(), snapshot_before);
    assert!(engine.inner.testing_back_no_target_authority_is_accepted());
    assert!(!engine.inner.testing_back_no_target_authority_is_cleanup());
    assert_eq!(engine.snapshot().availability(), &RouterAvailability::Ready);
    assert_eq!(
        engine.request(request).unwrap().status(),
        &RequestStatus::Queued
    );

    engine.admission = owning_admission;
    let installed = std::cell::RefCell::new(None);
    assert!(matches!(
        engine.begin_back_no_target_authority_settlement(owner, |batch| {
            installed.replace(Some(batch));
        }),
        BackNoTargetAuthorityBeginOutcome::Begun
    ));
    let batch = installed.into_inner().unwrap();
    assert_eq!(batch.batch().manifest_digest(), manifest_digest);
    assert_eq!(batch.batch().obligation_count(), obligation_count);
}

#[test]
fn back_no_target_authority_accepted_blocks_collect_and_new_admission() {
    let (mut engine, grant) = ready_engine();
    engine.record_top_slot_registered(&grant).unwrap();
    let lease = engine.confirm_host(grant);
    let (mut engine, candidate, world) =
        take_refrozen_back_no_target_candidate_from_with_world(engine);
    let request = candidate.evidence().request();
    let stamp = engine.history_admission_stamp(&world).unwrap();
    let queued = engine
        .push(RouteLocation::new("/").with_fragment("blocked-by-accepted"))
        .unwrap();
    let settlement =
        match engine.accept_back_no_target_authority_lost_with_retirement(candidate, || {}) {
            BackNoTargetAuthorityCoreOutcome::Accepted(owner) => owner,
            BackNoTargetAuthorityCoreOutcome::Mismatch { .. } => {
                panic!("the exact authority candidate must install Accepted")
            }
        };

    engine.collect();

    assert!(engine.action().is_none());
    assert_eq!(
        engine.request(request).unwrap().status(),
        &RequestStatus::Queued
    );
    assert_eq!(
        engine.request(queued).unwrap().status(),
        &RequestStatus::Queued
    );
    assert_eq!(
        engine.push(RouteLocation::new("/blocked")),
        Err(IntegrationError::AuthorityExists)
    );
    assert!(matches!(
        engine.prepare_back_admission(&world, &stamp),
        Err(PrepareBackAdmissionErrorKind::AuthorityRecovering)
    ));
    assert!(engine.inner.testing_back_no_target_authority_is_accepted());
    drop((lease, settlement));
}

#[test]
fn back_no_target_authority_completion_foreign_receiver_returns_whole_owner() {
    let (mut exact, request, batch, manifest_digest, obligation_count) =
        begin_exact_back_no_target_authority();
    let completion = batch.complete(
        manifest_digest,
        obligation_count,
        0x4155_5448_464f_5243,
        obligation_count,
    );
    let exact_before = exact.snapshot();
    let mut foreign = confirmed_engine();
    let foreign_before = foreign.snapshot();
    let callback_calls = std::cell::Cell::new(0usize);

    let completion = match foreign.complete_back_no_target_authority_cleanup(completion, || {
        callback_calls.set(callback_calls.get() + 1);
    }) {
        BackNoTargetAuthorityCleanupCompletionOutcome::Mismatch { owner, evidence } => {
            assert!(matches!(
                evidence,
                BackNoTargetAuthorityCleanupMismatchEvidence::Receiver(_)
            ));
            owner
        }
        BackNoTargetAuthorityCleanupCompletionOutcome::Terminal(_) => {
            panic!("a foreign receiver must return the whole completion owner")
        }
    };

    assert_eq!(callback_calls.get(), 0);
    assert_eq!(foreign.snapshot(), foreign_before);
    assert_eq!(exact.snapshot(), exact_before);
    assert!(exact.inner.testing_back_no_target_authority_is_cleanup());

    let exact_calls = std::cell::Cell::new(0usize);
    assert!(matches!(
        exact.complete_back_no_target_authority_cleanup(completion, || {
            exact_calls.set(exact_calls.get() + 1);
        }),
        BackNoTargetAuthorityCleanupCompletionOutcome::Terminal(_)
    ));
    assert_eq!(exact_calls.get(), 1);
    assert!(
        !exact
            .inner
            .testing_back_no_target_authority_is_outstanding()
    );
    assert!(matches!(
        exact.request(request).unwrap().status(),
        RequestStatus::Failed(failure)
            if failure.kind() == crate::request::NavigationFailureKind::AuthorityLost
    ));
}

#[test]
fn back_no_target_authority_begin_orders_callback_before_cleanup_assignment() {
    let (engine, request, batch, manifest_digest, obligation_count) =
        begin_exact_back_no_target_authority();
    assert_eq!(batch.batch().manifest_digest(), manifest_digest);
    assert_eq!(batch.batch().obligation_count(), obligation_count);
    assert_eq!(
        engine.request(request).unwrap().status(),
        &RequestStatus::Running(NavigationPhase::Recovering)
    );
    assert_eq!(engine.snapshot().requested(), None);
}

#[test]
fn back_no_target_authority_completion_is_typed_and_consumes_retired_host_once() {
    let (mut mismatch_engine, _request, batch, manifest_digest, obligation_count) =
        begin_exact_back_no_target_authority();
    let wrong = batch.complete(
        manifest_digest,
        obligation_count,
        0x4155_5448_4241_4444,
        obligation_count.saturating_sub(1),
    );
    let mismatch_calls = std::cell::Cell::new(0usize);
    let (wrong, evidence) = match mismatch_engine
        .complete_back_no_target_authority_cleanup(wrong, || {
            mismatch_calls.set(mismatch_calls.get() + 1)
        }) {
        BackNoTargetAuthorityCleanupCompletionOutcome::Mismatch { owner, evidence } => {
            (owner, evidence)
        }
        BackNoTargetAuthorityCleanupCompletionOutcome::Terminal(_) => {
            panic!("wrong settlement facts must fail closed")
        }
    };
    assert_eq!(mismatch_calls.get(), 0);
    assert!(matches!(
        evidence,
        BackNoTargetAuthorityCleanupMismatchEvidence::Facts(_)
    ));
    assert!(
        mismatch_engine
            .inner
            .testing_back_no_target_authority_is_cleanup()
    );
    drop(wrong);

    let (mut engine, request, batch, manifest_digest, obligation_count) =
        begin_exact_back_no_target_authority();
    let completion = batch.complete(
        manifest_digest,
        obligation_count,
        0x4155_5448_4449_4745,
        obligation_count,
    );
    let callback_calls = std::cell::Cell::new(0usize);
    assert!(engine.inner.testing_back_no_target_authority_is_cleanup());
    match engine.complete_back_no_target_authority_cleanup(completion, || {
        callback_calls.set(callback_calls.get() + 1);
    }) {
        BackNoTargetAuthorityCleanupCompletionOutcome::Terminal(_) => {}
        BackNoTargetAuthorityCleanupCompletionOutcome::Mismatch { .. } => {
            panic!("exact structural completion must terminal once")
        }
    }
    assert_eq!(callback_calls.get(), 1);
    assert!(
        !engine
            .inner
            .testing_back_no_target_authority_is_outstanding()
    );
    let record = engine.request(request).unwrap();
    let RequestStatus::Failed(failure) = record.status() else {
        panic!("authority completion must publish the original terminal")
    };
    assert_eq!(
        failure.kind(),
        crate::request::NavigationFailureKind::AuthorityLost
    );
    assert_eq!(engine.snapshot().running_request(), None);
}

fn assert_logical_zero_mismatch(mismatch: PreparationReceiverMismatchView) {
    match mismatch.inner {
        CorePreparationReceiverMismatchProjection::LogicalZero {
            expected: _,
            observed: _,
        } => {}
        _ => panic!("logical-zero rejection must retain its typed receiver/source evidence"),
    }
}

#[test]
fn back_no_target_logical_zero_approval_requires_exact_core_candidate() {
    let (mut engine, candidate) = take_refrozen_back_no_target_candidate();
    let mut foreign = confirmed_engine();
    let exact_before_foreign = engine.inner.testing_snapshot();
    let foreign_before = foreign.inner.testing_snapshot();
    let (candidate, mismatch) = match foreign.approve_back_no_target_logical_zero(candidate) {
        BackNoTargetApprovalOutcome::Mismatch {
            candidate,
            mismatch,
        } => (candidate, mismatch),
        BackNoTargetApprovalOutcome::Approved(_) => {
            panic!("a foreign engine must not approve another engine's candidate")
        }
    };
    assert_logical_zero_mismatch(mismatch);
    assert_eq!(engine.inner.testing_snapshot(), exact_before_foreign);
    assert_eq!(foreign.inner.testing_snapshot(), foreign_before);

    let exact_before = engine.inner.testing_snapshot();
    match engine.approve_back_no_target_logical_zero(candidate) {
        BackNoTargetApprovalOutcome::Approved(_) => {
            assert_eq!(engine.inner.testing_snapshot(), exact_before);
        }
        BackNoTargetApprovalOutcome::Mismatch { .. } => {
            assert_eq!(engine.inner.testing_snapshot(), exact_before);
            panic!("exact core logical-zero candidate must receive opaque approval");
        }
    }

    let (mut current_owner_drift, candidate) = take_refrozen_back_no_target_candidate();
    current_owner_drift
        .push(RouteLocation::new("/").with_fragment("logical-zero-owner-drift"))
        .expect("the real drift request reserves one normal current owner");
    current_owner_drift.collect();
    let before_current_owner_mismatch = current_owner_drift.inner.testing_snapshot();
    let mismatch = match current_owner_drift.approve_back_no_target_logical_zero(candidate) {
        BackNoTargetApprovalOutcome::Mismatch {
            candidate,
            mismatch,
        } => {
            drop(candidate);
            mismatch
        }
        BackNoTargetApprovalOutcome::Approved(_) => {
            panic!("a current execution owner must reject logical-zero approval")
        }
    };
    assert_logical_zero_mismatch(mismatch);
    assert_eq!(
        current_owner_drift.inner.testing_snapshot(),
        before_current_owner_mismatch
    );

    let (mut source_drift, candidate) = take_refrozen_back_no_target_candidate();
    settle_changed_history_push(
        &mut source_drift,
        RouteLocation::new("/").with_fragment("logical-zero-predecessor-drift"),
    );
    let before_source_mismatch = source_drift.inner.testing_snapshot();
    let mismatch = match source_drift.approve_back_no_target_logical_zero(candidate) {
        BackNoTargetApprovalOutcome::Mismatch {
            candidate,
            mismatch,
        } => {
            drop(candidate);
            mismatch
        }
        BackNoTargetApprovalOutcome::Approved(_) => {
            panic!("a changed source with a live predecessor must reject approval")
        }
    };
    assert_logical_zero_mismatch(mismatch);
    assert_eq!(
        source_drift.inner.testing_snapshot(),
        before_source_mismatch
    );
}

#[test]
fn back_no_target_ready_batch_projection_preserves_exact_resolution_evidence() {
    let (mut exact, candidate) = take_refrozen_back_no_target_candidate();
    let expected_evidence = candidate.evidence();
    let approved = match exact.approve_back_no_target_logical_zero(candidate) {
        BackNoTargetApprovalOutcome::Approved(approved) => approved,
        BackNoTargetApprovalOutcome::Mismatch { .. } => {
            panic!("the real exact candidate must receive logical-zero approval")
        }
    };
    let exact_before = exact.inner.testing_snapshot();
    let exact_callback_calls = std::cell::Cell::new(0usize);
    let manifest_digest = 0x4e4f_5441_5247_4554;
    let expected_completion_digest = 0x434f_4d50_4c45_5445;
    let prepared = match exact.accept_back_no_target_ready_with_canonical_zero_bind(
        approved,
        manifest_digest,
        0,
        expected_completion_digest,
        || exact_callback_calls.set(exact_callback_calls.get() + 1),
    ) {
        BackNoTargetReadyCoreOutcome::Prepared(prepared) => prepared,
        BackNoTargetReadyCoreOutcome::Mismatch { .. } => {
            panic!("the unchanged exact approved candidate must prepare publication")
        }
    };
    assert_eq!(
        exact_callback_calls.get(),
        1,
        "the exact Ready receiver must invoke the canonical-zero callback once"
    );
    assert_eq!(
        exact.inner.testing_snapshot(),
        exact_before,
        "sealed Ready preparation must leave Core public and semantic state zero-write"
    );

    let (mut owner_engine, candidate) = take_refrozen_back_no_target_candidate();
    let fresh_approved = match owner_engine.approve_back_no_target_logical_zero(candidate) {
        BackNoTargetApprovalOutcome::Approved(approved) => approved,
        BackNoTargetApprovalOutcome::Mismatch { .. } => {
            panic!("the fresh real candidate must receive logical-zero approval")
        }
    };
    let mut foreign = confirmed_engine();
    let owner_before_foreign = owner_engine.inner.testing_snapshot();
    let foreign_before = foreign.inner.testing_snapshot();
    let foreign_callback_calls = std::cell::Cell::new(0usize);
    let (returned_approved, mismatch) = match foreign
        .accept_back_no_target_ready_with_canonical_zero_bind(
            fresh_approved,
            manifest_digest,
            0,
            expected_completion_digest,
            || foreign_callback_calls.set(foreign_callback_calls.get() + 1),
        ) {
        BackNoTargetReadyCoreOutcome::Mismatch { approved, mismatch } => (approved, mismatch),
        BackNoTargetReadyCoreOutcome::Prepared(_) => {
            panic!("a foreign Ready receiver must not prepare another engine's publication")
        }
    };
    assert_eq!(
        foreign_callback_calls.get(),
        0,
        "foreign Ready receiver mismatch must invoke the callback zero times"
    );
    match mismatch.inner {
        CorePreparationReceiverMismatchProjection::LogicalZero {
            expected: _,
            observed: _,
        } => {}
        _ => panic!("foreign Ready mismatch must retain logical-zero expected/observed"),
    }
    assert_eq!(owner_engine.inner.testing_snapshot(), owner_before_foreign);
    assert_eq!(foreign.inner.testing_snapshot(), foreign_before);

    let returned_callback_calls = std::cell::Cell::new(0usize);
    match owner_engine.accept_back_no_target_ready_with_canonical_zero_bind(
        returned_approved,
        manifest_digest,
        0,
        expected_completion_digest,
        || returned_callback_calls.set(returned_callback_calls.get() + 1),
    ) {
        BackNoTargetReadyCoreOutcome::Prepared(_) => {}
        BackNoTargetReadyCoreOutcome::Mismatch { .. } => {
            panic!("the complete returned approved owner must remain exactly consumable")
        }
    }
    assert_eq!(
        returned_callback_calls.get(),
        1,
        "the restored exact receiver must consume the returned approved owner once"
    );

    assert!(
        prepared
            .batch()
            .matches_resolution_evidence(&expected_evidence),
        "RED: prepared no-target cleanup batch projection must freeze the candidate's complete BackResolutionEvidence"
    );
    assert_eq!(prepared.batch().manifest_digest(), manifest_digest);
    assert_eq!(prepared.batch().obligation_count(), 0);
    assert_eq!(
        prepared.batch().expected_completion_digest(),
        expected_completion_digest
    );

    let installed_before_publication = std::cell::Cell::new(false);
    exact.publish_prepared_back_no_target(prepared, |installation| {
        assert!(
            installation
                .batch()
                .matches_resolution_evidence(&expected_evidence)
        );
        assert_eq!(installation.batch().manifest_digest(), manifest_digest);
        assert_eq!(installation.batch().obligation_count(), 0);
        assert_eq!(
            installation.batch().expected_completion_digest(),
            expected_completion_digest
        );
        installed_before_publication.set(true);
    });
    assert!(installed_before_publication.get());
    let published = exact
        .request(expected_evidence.request())
        .expect("the published no-target request remains retained");
    assert_eq!(
        published.status(),
        &RequestStatus::Running(NavigationPhase::CleanupPending)
    );
    let published_kinds = published
        .trace()
        .iter()
        .rev()
        .take(2)
        .map(NavigationTraceEvent::kind)
        .collect::<Vec<_>>();
    assert_eq!(
        published_kinds,
        vec![
            NavigationTraceEventKind::RequestPhaseChanged,
            NavigationTraceEventKind::HistoryIntentRejected,
        ]
    );

    let (mut nonzero_engine, candidate) = take_refrozen_back_no_target_candidate();
    let nonzero_request = candidate.evidence().request();
    let approved = match nonzero_engine.approve_back_no_target_logical_zero(candidate) {
        BackNoTargetApprovalOutcome::Approved(approved) => approved,
        BackNoTargetApprovalOutcome::Mismatch { .. } => {
            panic!("the exact nonzero-count fixture must approve before Ready")
        }
    };
    let nonzero_before = nonzero_engine.inner.testing_snapshot();
    let nonzero_callback_calls = std::cell::Cell::new(0usize);
    match nonzero_engine.accept_back_no_target_ready_with_canonical_zero_bind(
        approved,
        manifest_digest,
        1,
        expected_completion_digest,
        || nonzero_callback_calls.set(nonzero_callback_calls.get() + 1),
    ) {
        BackNoTargetReadyCoreOutcome::Mismatch { approved, mismatch } => {
            match mismatch.inner {
                CorePreparationReceiverMismatchProjection::BackNoTargetReady(
                    crate::engine::CoreBackNoTargetReadyMismatchProjection::Manifest {
                        request,
                        expected,
                        observed,
                    },
                ) => {
                    assert_eq!(request, nonzero_request);
                    assert_eq!(expected.manifest_digest, manifest_digest);
                    assert_eq!(expected.obligation_count, 0);
                    assert_eq!(observed.manifest_digest, manifest_digest);
                    assert_eq!(observed.obligation_count, 1);
                }
                _ => panic!(
                    "nonzero no-target commitment must retain typed expected/observed evidence"
                ),
            }
            drop(approved);
        }
        BackNoTargetReadyCoreOutcome::Prepared(_) => {
            panic!("a nonzero no-target manifest must remain opaque and reject Ready")
        }
    }
    assert_eq!(nonzero_callback_calls.get(), 0);
    assert_eq!(nonzero_engine.inner.testing_snapshot(), nonzero_before);

    let (mut host_drift_engine, candidate) = take_refrozen_back_no_target_candidate();
    let approved = match host_drift_engine.approve_back_no_target_logical_zero(candidate) {
        BackNoTargetApprovalOutcome::Approved(approved) => approved,
        BackNoTargetApprovalOutcome::Mismatch { .. } => {
            panic!("the host-drift fixture must approve before its host changes")
        }
    };
    assert!(host_drift_engine.inner.testing_remove_back_no_target_host());
    let host_drift_before = host_drift_engine.inner.testing_snapshot();
    let host_drift_callback_calls = std::cell::Cell::new(0usize);
    match host_drift_engine.accept_back_no_target_ready_with_canonical_zero_bind(
        approved,
        manifest_digest,
        0,
        expected_completion_digest,
        || host_drift_callback_calls.set(host_drift_callback_calls.get() + 1),
    ) {
        BackNoTargetReadyCoreOutcome::Mismatch { approved, .. } => drop(approved),
        BackNoTargetReadyCoreOutcome::Prepared(_) => {
            panic!("a changed HostVersion receiver must reject Ready")
        }
    }
    assert_eq!(host_drift_callback_calls.get(), 0);
    assert_eq!(
        host_drift_engine.inner.testing_snapshot(),
        host_drift_before
    );
}

fn take_published_back_no_target_cleanup() -> (
    RouterEngine,
    NavigationRequestId,
    BackNoTargetCleanupInstallation,
    u64,
    u64,
) {
    let (mut engine, candidate) = take_refrozen_back_no_target_candidate();
    let request = candidate.evidence().request();
    let approved = match engine.approve_back_no_target_logical_zero(candidate) {
        BackNoTargetApprovalOutcome::Approved(approved) => approved,
        BackNoTargetApprovalOutcome::Mismatch { .. } => {
            panic!("the exact completion fixture must receive logical-zero approval")
        }
    };
    let manifest_digest = 0x4e4f_5441_5247_4554;
    let completion_digest = 0x434f_4d50_4c45_5445;
    let prepared = match engine.accept_back_no_target_ready_with_canonical_zero_bind(
        approved,
        manifest_digest,
        0,
        completion_digest,
        || {},
    ) {
        BackNoTargetReadyCoreOutcome::Prepared(prepared) => prepared,
        BackNoTargetReadyCoreOutcome::Mismatch { .. } => {
            panic!("the exact completion fixture must prepare publication")
        }
    };
    let installation = std::cell::RefCell::new(None);
    engine.publish_prepared_back_no_target(prepared, |owner| {
        installation.replace(Some(owner));
    });
    (
        engine,
        request,
        installation
            .into_inner()
            .expect("publication must hand the whole installation to its closure"),
        manifest_digest,
        completion_digest,
    )
}

#[test]
fn back_no_target_exact_zero_completion_is_typed_and_terminal_once() {
    for facts in [
        (0x4241_444d_414e_4946, 0, 0x434f_4d50_4c45_5445, 0),
        (0x4e4f_5441_5247_4554, 1, 0x434f_4d50_4c45_5445, 0),
        (0x4e4f_5441_5247_4554, 0, 0x434f_4d50_4c45_5444, 0),
        (0x4e4f_5441_5247_4554, 0, 0x434f_4d50_4c45_5445, 1),
    ] {
        let (mut engine, _request, installation, _manifest_digest, _completion_digest) =
            take_published_back_no_target_cleanup();
        let owner = installation.complete(facts.0, facts.1, facts.2, facts.3);
        let before = engine.inner.testing_snapshot();
        let callback_calls = std::cell::Cell::new(0usize);
        let (owner, mismatch) = match engine
            .complete_back_no_target_cleanup(owner, || callback_calls.set(callback_calls.get() + 1))
        {
            BackNoTargetCleanupCompletionOutcome::Mismatch { owner, mismatch } => (owner, mismatch),
            BackNoTargetCleanupCompletionOutcome::Terminal(_) => {
                panic!("wrong no-target completion facts must fail closed")
            }
        };
        assert_eq!(callback_calls.get(), 0);
        assert_eq!(engine.inner.testing_snapshot(), before);
        assert!(matches!(
            mismatch.inner,
            CorePreparationReceiverMismatchProjection::BackNoTargetCompletion { .. }
        ));

        let replay_callback_calls = std::cell::Cell::new(0usize);
        match engine.complete_back_no_target_cleanup(owner, || {
            replay_callback_calls.set(replay_callback_calls.get() + 1)
        }) {
            BackNoTargetCleanupCompletionOutcome::Mismatch { owner, .. } => drop(owner),
            BackNoTargetCleanupCompletionOutcome::Terminal(_) => {
                panic!("an immutable wrong-facts owner must remain fail closed")
            }
        }
        assert_eq!(replay_callback_calls.get(), 0);
        assert_eq!(engine.inner.testing_snapshot(), before);
    }

    let (mut exact, request, installation, manifest_digest, completion_digest) =
        take_published_back_no_target_cleanup();
    let owner = installation.complete(manifest_digest, 0, completion_digest, 0);
    let exact_before_foreign = exact.inner.testing_snapshot();
    let mut foreign = confirmed_engine();
    let foreign_before = foreign.inner.testing_snapshot();
    let foreign_callback_calls = std::cell::Cell::new(0usize);
    let (owner, mismatch) = match foreign.complete_back_no_target_cleanup(owner, || {
        foreign_callback_calls.set(foreign_callback_calls.get() + 1)
    }) {
        BackNoTargetCleanupCompletionOutcome::Mismatch { owner, mismatch } => (owner, mismatch),
        BackNoTargetCleanupCompletionOutcome::Terminal(_) => {
            panic!("a foreign engine must return the whole completion owner")
        }
    };
    assert_eq!(foreign_callback_calls.get(), 0);
    assert_eq!(exact.inner.testing_snapshot(), exact_before_foreign);
    assert_eq!(foreign.inner.testing_snapshot(), foreign_before);
    assert!(matches!(
        mismatch.inner,
        CorePreparationReceiverMismatchProjection::BackNoTargetCompletion { .. }
    ));

    let before_public = exact.snapshot();
    let exact_callback_calls = std::cell::Cell::new(0usize);
    match exact.complete_back_no_target_cleanup(owner, || {
        exact_callback_calls.set(exact_callback_calls.get() + 1)
    }) {
        BackNoTargetCleanupCompletionOutcome::Terminal(terminal) => drop(terminal),
        BackNoTargetCleanupCompletionOutcome::Mismatch { .. } => {
            panic!("the returned canonical owner must remain exact for its original engine")
        }
    }
    assert_eq!(exact_callback_calls.get(), 1);
    let after_public = exact.snapshot();
    assert_eq!(after_public.active(), before_public.active());
    assert_eq!(after_public.history(), before_public.history());
    assert_eq!(after_public.running_request(), None);
    let terminal = exact
        .request(request)
        .expect("the exact no-target terminal remains retained");
    let RequestStatus::Failed(failure) = terminal.status() else {
        panic!("exact zero completion must fail the no-target request")
    };
    assert_eq!(
        failure.kind(),
        crate::request::NavigationFailureKind::BackTargetUnavailable
    );
    assert_eq!(
        terminal
            .trace()
            .iter()
            .rev()
            .take(2)
            .map(NavigationTraceEvent::kind)
            .collect::<Vec<_>>(),
        vec![
            NavigationTraceEventKind::RequestTerminal,
            NavigationTraceEventKind::CleanupSettled,
        ]
    );
}

fn take_back_target_driver_frame_task() -> (
    RouterEngine,
    HistoryExecutionBindingView,
    LifecycleContinuationCapacity,
    RootFrameTask,
) {
    let mut exact = confirmed_engine();
    settle_push(
        &mut exact,
        RouteLocation::new("/").with_fragment("driver-target"),
    );
    settle_changed_history_push(
        &mut exact,
        RouteLocation::new("/").with_fragment("driver-source"),
    );
    let owner = take_verified_back_target(&mut exact);
    let resume = match exact.resume_back_target_with_retirement(owner, || {}) {
        BackTargetCoreResumeOutcome::Resumed(BackTargetStart::Ready(resume)) => resume,
        BackTargetCoreResumeOutcome::Resumed(BackTargetStart::FailureCleanup(_)) => {
            panic!("an unchanged depth-one Back target must not enter failure cleanup")
        }
        BackTargetCoreResumeOutcome::Permanent(_) => {
            panic!("an unchanged depth-one Back target must resume")
        }
        BackTargetCoreResumeOutcome::Mismatch { .. } => {
            panic!("the exact depth-one Back target receiver must match")
        }
    };
    let (action, history, continuation) = resume.into_parts();
    let BackTargetResumeAction::FrameTask(task) = action else {
        panic!("the changed depth-one Back target must issue one real frame task")
    };
    (exact, history, continuation, task)
}

fn take_back_target_nested_parent_frame_task() -> (
    RouterEngine,
    HistoryExecutionBindingView,
    LifecycleContinuationCapacity,
    RootFrameTask,
) {
    let mut exact = confirmed_back_target_nested_engine();
    settle_nested_history_command(
        &mut exact,
        HistoryFixtureCommand::Push,
        RouteLocation::new("/items/1").with_fragment("applied-nested-target"),
    );
    settle_nested_history_command(
        &mut exact,
        HistoryFixtureCommand::Push,
        RouteLocation::new("/").with_fragment("applied-nested-source"),
    );
    let owner = take_verified_back_target(&mut exact);
    let resume = match exact.resume_back_target_with_retirement(owner, || {}) {
        BackTargetCoreResumeOutcome::Resumed(BackTargetStart::Ready(resume)) => resume,
        BackTargetCoreResumeOutcome::Resumed(BackTargetStart::FailureCleanup(_)) => {
            panic!("the unchanged nested Back target must not enter failure cleanup")
        }
        BackTargetCoreResumeOutcome::Permanent(_) => {
            panic!("the unchanged nested Back target must resume")
        }
        BackTargetCoreResumeOutcome::Mismatch { .. } => {
            panic!("the exact nested Back target receiver must match")
        }
    };
    let (action, history, continuation) = resume.into_parts();
    let BackTargetResumeAction::FrameTask(task) = action else {
        panic!("the changed nested parent must issue one real frame task")
    };
    (exact, history, continuation, task)
}

#[derive(Clone, Copy)]
enum ExpectedBackTargetResumeAction {
    FrameTask,
    MountRequest,
    Commit,
}

fn assert_back_target_wrong_receiver_calls_zero(
    owner: VerifiedBackTargetExecutionOwner,
) -> VerifiedBackTargetExecutionOwner {
    let callback_calls = std::cell::Cell::new(0);
    let mut foreign = confirmed_engine();
    let owner = match foreign.resume_back_target_with_retirement(owner, || {
        callback_calls.set(callback_calls.get() + 1);
    }) {
        BackTargetCoreResumeOutcome::Mismatch { owner, .. } => owner,
        BackTargetCoreResumeOutcome::Resumed(_) => {
            panic!("a foreign receiver must not resume the exact target owner")
        }
        BackTargetCoreResumeOutcome::Permanent(_) => {
            panic!("a foreign receiver mismatch must preserve the verified target owner")
        }
    };
    assert_eq!(
        callback_calls.get(),
        0,
        "receiver mismatch must not invoke the retirement callback"
    );
    owner
}

fn assert_back_target_receiver_fixture(
    mut exact: RouterEngine,
    expected: ExpectedBackTargetResumeAction,
) {
    let owner = take_verified_back_target(&mut exact);
    let owner = assert_back_target_wrong_receiver_calls_zero(owner);
    let callback_calls = std::cell::Cell::new(0);

    let outcome = exact.resume_back_target_with_retirement(owner, || {
        callback_calls.set(callback_calls.get() + 1);
    });
    assert_eq!(
        callback_calls.get(),
        1,
        "the exact receiver must invoke the retirement callback exactly once"
    );
    match outcome {
        BackTargetCoreResumeOutcome::Resumed(BackTargetStart::Ready(resume)) => {
            let (action, _execution, _continuation) = resume.into_parts();
            assert!(
                matches!(
                    (expected, action),
                    (
                        ExpectedBackTargetResumeAction::FrameTask,
                        BackTargetResumeAction::FrameTask(_)
                    ) | (
                        ExpectedBackTargetResumeAction::MountRequest,
                        BackTargetResumeAction::MountRequest(_)
                    ) | (
                        ExpectedBackTargetResumeAction::Commit,
                        BackTargetResumeAction::Commit(_)
                    )
                ),
                "the exact receiver must return the real reconciliation action"
            );
        }
        BackTargetCoreResumeOutcome::Resumed(BackTargetStart::FailureCleanup(_)) => {
            panic!("a non-exhausted fixture must not enter failure cleanup")
        }
        BackTargetCoreResumeOutcome::Permanent(_) => {
            panic!("the unchanged live history source must resume, not become permanent")
        }
        BackTargetCoreResumeOutcome::Mismatch { .. } => {
            panic!("the exact receiver must resume its verified target owner")
        }
    }
}

fn assert_back_target_permanent_zero_write(
    mut engine: RouterEngine,
    mutate: impl FnOnce(&mut RouterEngine, &mut VerifiedBackTargetExecutionOwner),
) {
    let mut owner = take_verified_back_target(&mut engine);
    mutate(&mut engine, &mut owner);
    let before = engine.inner.testing_snapshot();
    let callback_calls = std::cell::Cell::new(0);

    let outcome = engine.resume_back_target_with_retirement(owner, || {
        callback_calls.set(callback_calls.get() + 1);
    });

    assert_eq!(callback_calls.get(), 1);
    assert!(matches!(outcome, BackTargetCoreResumeOutcome::Permanent(_)));
    assert_eq!(engine.inner.testing_snapshot(), before);
    assert!(engine.action().is_none());
}

fn direct_back_target_fixture() -> RouterEngine {
    let mut engine = confirmed_engine();
    settle_push(
        &mut engine,
        RouteLocation::new("/").with_fragment("prepared-target"),
    );
    settle_changed_history_push(
        &mut engine,
        RouteLocation::new("/").with_fragment("prepared-source"),
    );
    engine
}

fn take_source_refreeze_back_target_permanent_owner(
    engine: &mut RouterEngine,
    fragment: &'static str,
) -> BackTargetPermanentOwner {
    use crate::history_authority::BackTargetPermanentCauseSnapshot;

    let owner = take_verified_back_target(engine);
    settle_changed_history_push(engine, RouteLocation::new("/").with_fragment(fragment));
    let retirement_calls = std::cell::Cell::new(0usize);
    let owner = match engine.resume_back_target_with_retirement(owner, || {
        retirement_calls.set(retirement_calls.get() + 1);
    }) {
        BackTargetCoreResumeOutcome::Permanent(owner) => owner,
        BackTargetCoreResumeOutcome::Resumed(_) => {
            panic!("the real history push must form a SourceRefreeze permanent owner")
        }
        BackTargetCoreResumeOutcome::Mismatch { .. } => {
            panic!("the exact receiver must classify the real source refreeze")
        }
    };
    assert_eq!(retirement_calls.get(), 1);
    assert_eq!(
        owner.testing_evidence_snapshot().cause(),
        BackTargetPermanentCauseSnapshot::SourceRefreeze
    );
    owner
}

fn assert_back_target_permanent_settlement_mismatch_zero_write(
    mut engine: RouterEngine,
    owner: BackTargetPermanentOwner,
    drift: &str,
) {
    let expected_evidence = owner.evidence();
    let expected_target = owner
        .target_location()
        .expect("the real permanent owner retains its target")
        .clone();
    let expected_owner_snapshot = owner.testing_evidence_snapshot();
    let before = engine.inner.testing_snapshot();

    let returned = match engine.settle_back_target_permanent_exact(owner) {
        BackTargetPermanentSettlementOutcome::Mismatch { owner, evidence } => {
            assert_eq!(evidence, expected_evidence);
            owner
        }
        BackTargetPermanentSettlementOutcome::Settled(_) => {
            panic!("{drift} must reject permanent settlement")
        }
    };

    assert_eq!(returned.evidence(), expected_evidence);
    assert_eq!(returned.target_location(), Some(&expected_target));
    assert_eq!(
        returned.testing_evidence_snapshot(),
        expected_owner_snapshot
    );
    assert_eq!(
        engine.inner.testing_snapshot(),
        before,
        "{drift} mismatch must be a semantic zero-write"
    );
}

fn back_target_busy_running_donor() -> RouterEngine {
    let mut donor = confirmed_engine();
    donor
        .push(RouteLocation::new("/").with_fragment("busy-donor"))
        .expect("the donor accepts one real request");
    donor.collect();
    donor
}

fn back_target_busy_prepared_publication_donor() -> RouterEngine {
    let mut donor = back_target_busy_running_donor();
    let EngineAction::FrameTask(task) = donor.action().expect("the donor has one real action")
    else {
        panic!("the depth-one donor must issue a real frame task")
    };
    let ticket = donor
        .report_applied(task)
        .expect("the real donor frame report reaches commit");
    donor
        .prepare_commit(&ticket, CleanupManifest::empty())
        .expect("the donor installs real prepared publication authority");
    donor
}

fn back_target_busy_history_preparation_error_donor() -> RouterEngine {
    let mut donor = confirmed_nested_engine();
    settle_nested_history_command(
        &mut donor,
        HistoryFixtureCommand::Push,
        RouteLocation::new("/items/1"),
    );
    donor
        .replace(RouteLocation::new("/items/2"))
        .expect("the donor accepts a real nested replacement");
    donor.collect();
    let ticket = loop {
        match donor.action().expect("the donor retains one real action") {
            EngineAction::FrameTask(task) => {
                let outlets = donor
                    .expected_child_outlet(&task)
                    .expect("the donor frame task has a real outlet projection")
                    .into_iter()
                    .collect();
                donor
                    .report_applied_with_outlets(task, outlets)
                    .expect("the donor accepts its real frame report");
            }
            EngineAction::MountRequest(mount) => {
                let receipt = donor.resolve_mount(mount).unwrap().attest_receipt(0x71);
                let completion = donor.accept_mount_receipt(receipt).unwrap().complete(0x73);
                donor.complete_mount_registration(completion).unwrap();
            }
            EngineAction::Commit(ticket) => break ticket,
            EngineAction::FailureCleanup(_) | EngineAction::BackResolution(_) => {
                panic!("the unchanged nested donor must reach a real commit")
            }
        }
    };
    let logical_roots = donor
        .reconciliation_projection_for_commit(&ticket)
        .unwrap()
        .leaving()
        .map(|leaving| leaving.version().clone())
        .collect::<Vec<_>>();
    let obligation_count = logical_roots.len();
    assert!(donor.inner.testing_drift_current_history_binding());
    let manifest = if obligation_count == 0 {
        CleanupManifest::empty()
    } else {
        CleanupManifest::new(logical_roots, 0x4255_5359_4552_524f, obligation_count)
    };
    assert!(matches!(
        donor.prepare_commit(&ticket, manifest),
        Err(IntegrationError::Stale)
    ));
    donor
}

fn back_target_busy_donor(slot: BackTargetBusyReceiverSlot) -> RouterEngine {
    match slot {
        BackTargetBusyReceiverSlot::Action
        | BackTargetBusyReceiverSlot::Current
        | BackTargetBusyReceiverSlot::CurrentHistoryCapability => back_target_busy_running_donor(),
        BackTargetBusyReceiverSlot::PendingNoTargetBack => {
            let mut donor = confirmed_engine();
            settle_push(&mut donor, RouteLocation::new("/"));
            donor
        }
        BackTargetBusyReceiverSlot::PendingBackNoTargetAuthority => {
            take_accepted_back_no_target_authority().0
        }
        BackTargetBusyReceiverSlot::PendingHistoryPreparationError => {
            back_target_busy_history_preparation_error_donor()
        }
        BackTargetBusyReceiverSlot::PreparedPublicationAuthority => {
            back_target_busy_prepared_publication_donor()
        }
        BackTargetBusyReceiverSlot::CurrentRequest => confirmed_engine(),
    }
}

fn assert_back_target_busy_receiver_calls_zero(slot: BackTargetBusyReceiverSlot) {
    let mut exact = direct_back_target_fixture();
    let owner = take_verified_back_target(&mut exact);
    let expected_evidence = owner.evidence();
    let expected_target = owner.target_location().clone();
    let mut donor = back_target_busy_donor(slot);
    exact
        .inner
        .testing_move_back_target_busy_receiver_slot_from(&mut donor.inner, slot);
    let before = exact.inner.testing_snapshot();
    let callback_calls = std::cell::Cell::new(0usize);

    let outcome = exact.resume_back_target_with_retirement(owner, || {
        callback_calls.set(callback_calls.get() + 1);
    });

    assert_eq!(
        callback_calls.get(),
        0,
        "busy {slot:?} must reject before retirement"
    );
    let returned = match outcome {
        BackTargetCoreResumeOutcome::Mismatch { owner, evidence } => {
            assert_eq!(evidence, expected_evidence);
            owner
        }
        BackTargetCoreResumeOutcome::Resumed(_) => {
            panic!("busy {slot:?} must return the whole verified owner as Mismatch")
        }
        BackTargetCoreResumeOutcome::Permanent(_) => {
            panic!("busy {slot:?} must not mint a Permanent owner")
        }
    };
    assert_eq!(returned.evidence(), expected_evidence);
    assert_eq!(returned.target_location(), &expected_target);
    assert_eq!(
        exact.classify_back_resolution_evidence(&expected_evidence),
        BackResolutionEvidenceClassification::ConsumedReplay
    );
    assert_eq!(
        exact.inner.testing_snapshot(),
        before,
        "busy {slot:?} mismatch must be a semantic zero-write"
    );
}

#[test]
fn back_target_prepares_all_fallible_work_before_retirement_callback() {
    assert_back_target_permanent_zero_write(direct_back_target_fixture(), |engine, _owner| {
        assert!(engine.inner.testing_begin_back_target_host_drift());
    });

    assert_back_target_permanent_zero_write(direct_back_target_fixture(), |engine, _owner| {
        engine
            .inner
            .testing_set_active_generation(RouteGeneration::testing_max());
    });

    let mut generation = direct_back_target_fixture();
    generation
        .inner
        .testing_set_active_generation(RouteGeneration::testing_max());
    assert_back_target_permanent_zero_write(generation, |_engine, _owner| {});
}

#[test]
fn back_target_reservation_truncation_mismatches_before_retirement() {
    let mut exact = nested_mount_back_fixture();
    let mut owner = take_verified_back_target(&mut exact);
    let expected_evidence = owner.evidence();
    let expected_target = owner.target_location().clone();
    owner.testing_truncate_reserved_frames(1);
    let before = exact.inner.testing_snapshot();
    let callback_calls = std::cell::Cell::new(0usize);

    let outcome = exact.resume_back_target_with_retirement(owner, || {
        callback_calls.set(callback_calls.get() + 1);
    });

    assert_eq!(
        callback_calls.get(),
        0,
        "reservation drift must reject before retirement"
    );
    let returned = match outcome {
        BackTargetCoreResumeOutcome::Mismatch { owner, evidence } => {
            assert_eq!(evidence, expected_evidence);
            owner
        }
        BackTargetCoreResumeOutcome::Resumed(_) => {
            panic!("reservation drift must not resume the changed owner")
        }
        BackTargetCoreResumeOutcome::Permanent(_) => {
            panic!("reservation drift must not mint a Permanent owner")
        }
    };
    assert_eq!(returned.evidence(), expected_evidence);
    assert_eq!(returned.target_location(), &expected_target);
    assert_eq!(
        exact.classify_back_resolution_evidence(&expected_evidence),
        BackResolutionEvidenceClassification::ConsumedReplay
    );
    assert_eq!(
        exact.inner.testing_snapshot(),
        before,
        "reservation mismatch must be a semantic zero-write"
    );
}

#[test]
fn back_target_permanent_settlement_rejects_independent_owner_source_and_record_drift() {
    let mut reservation_engine = direct_back_target_fixture();
    let mut reservation_owner = take_source_refreeze_back_target_permanent_owner(
        &mut reservation_engine,
        "permanent-reservation-drift",
    );
    reservation_owner.testing_truncate_reserved_frames(0);
    assert_back_target_permanent_settlement_mismatch_zero_write(
        reservation_engine,
        reservation_owner,
        "permanent owner reservation drift",
    );

    let mut source_engine = direct_back_target_fixture();
    let source_owner = take_source_refreeze_back_target_permanent_owner(
        &mut source_engine,
        "permanent-current-source-drift",
    );
    source_engine
        .inner
        .testing_move_back_target_current_source_cursor_back();
    assert_back_target_permanent_settlement_mismatch_zero_write(
        source_engine,
        source_owner,
        "current source drift",
    );

    let mut record_engine = direct_back_target_fixture();
    let record_owner = take_source_refreeze_back_target_permanent_owner(
        &mut record_engine,
        "permanent-retained-record-drift",
    );
    let record_request = record_owner.evidence().request();
    assert!(
        record_engine
            .inner
            .testing_transition_back_target_record_to_matching(record_request),
        "the retained Back record must transition through its real status input"
    );
    assert_back_target_permanent_settlement_mismatch_zero_write(
        record_engine,
        record_owner,
        "retained record drift",
    );
}

#[test]
fn back_target_pre_splice_permanent_settlement_terminals_once() {
    use crate::history_authority::{
        BackTargetAuthorityLossCause, BackTargetPermanentCauseSnapshot,
    };

    let mut capability = direct_back_target_fixture();
    let owner = take_verified_back_target(&mut capability);
    let capability_request = owner.evidence().request();
    capability
        .inner
        .testing_request_back_target_source_drift_before_freeze_once();
    let retirement_calls = std::cell::Cell::new(0usize);
    let outcome = capability.resume_back_target_with_retirement(owner, || {
        retirement_calls.set(retirement_calls.get() + 1);
    });
    assert_eq!(retirement_calls.get(), 1);
    let owner = match outcome {
        BackTargetCoreResumeOutcome::Permanent(owner) => owner,
        BackTargetCoreResumeOutcome::Resumed(_) => {
            panic!(
                "the armed post-refreeze seam must reach the production freeze_back drift predicate"
            )
        }
        BackTargetCoreResumeOutcome::Mismatch { .. } => {
            panic!("the exact receiver must not reject the defensive source recheck seam")
        }
    };
    let expected_evidence = owner.evidence();
    let expected_target = owner
        .target_location()
        .expect("the real SourceCapability owner retains its target")
        .clone();
    let capability_owner_snapshot = owner.testing_evidence_snapshot();
    assert_eq!(
        capability_owner_snapshot.cause(),
        BackTargetPermanentCauseSnapshot::SourceCapability
    );
    let (expected_source, observed_source) = capability_owner_snapshot.sources();
    assert_ne!(
        expected_source, observed_source,
        "the production HistorySourceDrift must retain distinct source facts"
    );
    let (expected_baseline, observed_baseline) = capability_owner_snapshot.baselines();
    assert_eq!(
        expected_baseline, observed_baseline,
        "the source-only seam must not alter unrelated preparation baseline facts"
    );

    let mut capability_foreign = confirmed_engine();
    let foreign_before = capability_foreign.inner.testing_snapshot();
    let exact_before_foreign = capability.inner.testing_snapshot();
    let owner = match capability_foreign.settle_back_target_permanent_exact(owner) {
        BackTargetPermanentSettlementOutcome::Mismatch { owner, evidence } => {
            assert_eq!(evidence, expected_evidence);
            assert_eq!(
                capability_foreign.classify_back_resolution_evidence(&evidence),
                BackResolutionEvidenceClassification::Foreign
            );
            owner
        }
        BackTargetPermanentSettlementOutcome::Settled(_) => {
            panic!("a foreign receiver must return the whole SourceCapability owner")
        }
    };
    assert_eq!(capability_foreign.inner.testing_snapshot(), foreign_before);
    assert_eq!(capability.inner.testing_snapshot(), exact_before_foreign);
    assert_eq!(owner.evidence(), expected_evidence);
    assert_eq!(owner.target_location(), Some(&expected_target));
    assert_eq!(owner.testing_evidence_snapshot(), capability_owner_snapshot);

    let before_settlement = capability.snapshot();
    let terminal_evidence = match capability.settle_back_target_permanent_exact(owner) {
        BackTargetPermanentSettlementOutcome::Settled(terminal) => terminal,
        BackTargetPermanentSettlementOutcome::Mismatch { .. } => {
            panic!("the exact receiver must terminal the SourceCapability owner")
        }
    };
    assert_eq!(
        terminal_evidence.testing_evidence_snapshot(),
        capability_owner_snapshot,
        "terminal evidence must conserve the Capability mapping, baselines, and owner facts"
    );
    let after_settlement = capability.snapshot();
    assert_eq!(after_settlement.active(), before_settlement.active());
    assert_eq!(after_settlement.history(), before_settlement.history());
    assert_eq!(after_settlement.running_request(), None);
    assert!(capability.action().is_none());
    let terminal = capability
        .request(capability_request)
        .expect("the SourceCapability terminal request remains retained");
    assert!(matches!(
        terminal.status(),
        RequestStatus::Failed(failure)
            if failure.kind() == crate::request::NavigationFailureKind::AuthorityLost
    ));
    assert_eq!(
        terminal
            .trace()
            .iter()
            .filter(|event| event.kind() == NavigationTraceEventKind::RequestTerminal)
            .count(),
        1
    );
    assert!(
        terminal
            .trace()
            .iter()
            .all(|event| event.kind() != NavigationTraceEventKind::CleanupSettled)
    );

    let mut baseline_drift = direct_back_target_fixture();
    let owner = take_verified_back_target(&mut baseline_drift);
    settle_changed_history_push(
        &mut baseline_drift,
        RouteLocation::new("/").with_fragment("baseline-owner-source-refreeze"),
    );
    let retirement_calls = std::cell::Cell::new(0usize);
    let owner = match baseline_drift.resume_back_target_with_retirement(owner, || {
        retirement_calls.set(retirement_calls.get() + 1);
    }) {
        BackTargetCoreResumeOutcome::Permanent(owner) => owner,
        BackTargetCoreResumeOutcome::Resumed(_) => {
            panic!("a real history push must form a SourceRefreeze permanent owner")
        }
        BackTargetCoreResumeOutcome::Mismatch { .. } => {
            panic!("the exact receiver must classify the real source refreeze")
        }
    };
    assert_eq!(retirement_calls.get(), 1);
    let expected_evidence = owner.evidence();
    let expected_target = owner
        .target_location()
        .expect("the real SourceRefreeze owner retains its target")
        .clone();
    let expected_owner_snapshot = owner.testing_evidence_snapshot();
    assert_eq!(
        expected_owner_snapshot.cause(),
        BackTargetPermanentCauseSnapshot::SourceRefreeze
    );
    assert!(baseline_drift.inner.testing_begin_back_target_host_drift());
    let before_baseline_mismatch = baseline_drift.inner.testing_snapshot();
    let returned = match baseline_drift.settle_back_target_permanent_exact(owner) {
        BackTargetPermanentSettlementOutcome::Mismatch { owner, evidence } => {
            assert_eq!(evidence, expected_evidence);
            owner
        }
        BackTargetPermanentSettlementOutcome::Settled(_) => {
            panic!("a changed complete baseline must return the whole permanent owner")
        }
    };
    assert_eq!(returned.evidence(), expected_evidence);
    assert_eq!(returned.target_location(), Some(&expected_target));
    assert_eq!(
        returned.testing_evidence_snapshot(),
        expected_owner_snapshot
    );
    assert_eq!(
        baseline_drift.classify_back_resolution_evidence(&expected_evidence),
        BackResolutionEvidenceClassification::ConsumedReplay
    );
    assert_eq!(
        baseline_drift.inner.testing_snapshot(),
        before_baseline_mismatch,
        "complete-baseline mismatch must be a semantic zero-write"
    );

    let mut exact = direct_back_target_fixture();
    let owner = take_verified_back_target(&mut exact);
    let request = owner.evidence().request();

    settle_changed_history_push(
        &mut exact,
        RouteLocation::new("/").with_fragment("post-resolution-source-drift"),
    );
    let before_resume = exact.inner.testing_snapshot();
    let retirement_calls = std::cell::Cell::new(0usize);
    let owner = match exact.resume_back_target_with_retirement(owner, || {
        retirement_calls.set(retirement_calls.get() + 1);
    }) {
        BackTargetCoreResumeOutcome::Permanent(owner) => owner,
        BackTargetCoreResumeOutcome::Resumed(_) => {
            panic!("a real post-resolution source drift must settle before ECS splice")
        }
        BackTargetCoreResumeOutcome::Mismatch { .. } => {
            panic!("the exact receiver must classify its source drift as permanent")
        }
    };
    assert_eq!(retirement_calls.get(), 1);
    assert_eq!(exact.inner.testing_snapshot(), before_resume);
    assert!(exact.action().is_none());

    let expected_evidence = owner.evidence();
    assert_eq!(
        exact.classify_back_resolution_evidence(&expected_evidence),
        BackResolutionEvidenceClassification::ConsumedReplay
    );

    let mut foreign = confirmed_engine();
    let foreign_before = foreign.inner.testing_snapshot();
    let exact_before_foreign = exact.inner.testing_snapshot();
    let owner = match foreign.settle_back_target_permanent_exact(owner) {
        BackTargetPermanentSettlementOutcome::Mismatch { owner, evidence } => {
            assert_eq!(evidence, expected_evidence);
            assert_eq!(
                foreign.classify_back_resolution_evidence(&evidence),
                BackResolutionEvidenceClassification::Foreign
            );
            owner
        }
        BackTargetPermanentSettlementOutcome::Settled(_) => {
            panic!("a foreign receiver must return the whole permanent owner")
        }
    };
    assert_eq!(foreign.inner.testing_snapshot(), foreign_before);
    assert_eq!(exact.inner.testing_snapshot(), exact_before_foreign);

    let source_owner_snapshot = owner.testing_evidence_snapshot();
    assert_eq!(
        source_owner_snapshot.cause(),
        BackTargetPermanentCauseSnapshot::SourceRefreeze
    );
    let before_settlement = exact.snapshot();
    let terminal_evidence = match exact.settle_back_target_permanent_exact(owner) {
        BackTargetPermanentSettlementOutcome::Settled(terminal) => terminal,
        BackTargetPermanentSettlementOutcome::Mismatch { .. } => {
            panic!("the exact receiver must terminal the returned permanent owner")
        }
    };
    let source_terminal_snapshot = terminal_evidence.testing_evidence_snapshot();

    let after_settlement = exact.snapshot();
    assert_eq!(after_settlement.active(), before_settlement.active());
    assert_eq!(after_settlement.history(), before_settlement.history());
    assert_eq!(after_settlement.running_request(), None);
    assert!(exact.action().is_none());
    let terminal = exact
        .request(request)
        .expect("the terminal Back request must remain retained");
    assert!(matches!(
        terminal.status(),
        RequestStatus::Failed(failure)
            if failure.kind() == crate::request::NavigationFailureKind::AuthorityLost
    ));
    assert_eq!(
        terminal
            .trace()
            .iter()
            .filter(|event| event.kind() == NavigationTraceEventKind::RequestTerminal)
            .count(),
        1
    );
    assert!(
        terminal
            .trace()
            .iter()
            .all(|event| event.kind() != NavigationTraceEventKind::CleanupSettled)
    );

    let mut host = direct_back_target_fixture();
    let owner = take_verified_back_target(&mut host);
    let host_request = owner.evidence().request();
    assert!(host.inner.testing_begin_back_target_host_drift());
    let retirement_calls = std::cell::Cell::new(0usize);
    let owner = match host.resume_back_target_with_retirement(owner, || {
        retirement_calls.set(retirement_calls.get() + 1);
    }) {
        BackTargetCoreResumeOutcome::Permanent(owner) => owner,
        BackTargetCoreResumeOutcome::Resumed(_) => {
            panic!("real Host baseline drift must become permanent before ECS splice")
        }
        BackTargetCoreResumeOutcome::Mismatch { .. } => {
            panic!("the exact receiver must classify its real Host baseline drift")
        }
    };
    assert_eq!(retirement_calls.get(), 1);
    let host_owner_snapshot = owner.testing_evidence_snapshot();
    assert_eq!(
        host_owner_snapshot.cause(),
        BackTargetPermanentCauseSnapshot::AuthorityLost(BackTargetAuthorityLossCause::Host)
    );
    let terminal_evidence = match host.settle_back_target_permanent_exact(owner) {
        BackTargetPermanentSettlementOutcome::Settled(terminal) => terminal,
        BackTargetPermanentSettlementOutcome::Mismatch { .. } => {
            panic!("the exact receiver must terminal the real Host permanent owner")
        }
    };
    let host_terminal_snapshot = terminal_evidence.testing_evidence_snapshot();
    let terminal = host
        .request(host_request)
        .expect("the exact Host settlement must retain its terminal request");
    assert!(matches!(
        terminal.status(),
        RequestStatus::Failed(failure)
            if failure.kind() == crate::request::NavigationFailureKind::AuthorityLost
    ));
    assert_eq!(
        terminal
            .trace()
            .iter()
            .filter(|event| event.kind() == NavigationTraceEventKind::RequestTerminal)
            .count(),
        1
    );

    let mut generation = direct_back_target_fixture();
    generation
        .inner
        .testing_set_active_generation(RouteGeneration::testing_max());
    let owner = take_verified_back_target(&mut generation);
    let generation_request = owner.evidence().request();
    let retirement_calls = std::cell::Cell::new(0usize);
    let owner = match generation.resume_back_target_with_retirement(owner, || {
        retirement_calls.set(retirement_calls.get() + 1);
    }) {
        BackTargetCoreResumeOutcome::Permanent(owner) => owner,
        BackTargetCoreResumeOutcome::Resumed(_) => {
            panic!("real generation exhaustion must become permanent before ECS splice")
        }
        BackTargetCoreResumeOutcome::Mismatch { .. } => {
            panic!("the exact receiver must classify its real generation exhaustion")
        }
    };
    assert_eq!(retirement_calls.get(), 1);
    let generation_owner_snapshot = owner.testing_evidence_snapshot();
    assert_eq!(
        generation_owner_snapshot.cause(),
        BackTargetPermanentCauseSnapshot::AuthorityLost(BackTargetAuthorityLossCause::Generation)
    );
    let terminal_evidence = match generation.settle_back_target_permanent_exact(owner) {
        BackTargetPermanentSettlementOutcome::Settled(terminal) => terminal,
        BackTargetPermanentSettlementOutcome::Mismatch { .. } => {
            panic!("the exact receiver must terminal the real Generation permanent owner")
        }
    };
    let generation_terminal_snapshot = terminal_evidence.testing_evidence_snapshot();
    let terminal = generation
        .request(generation_request)
        .expect("the exact Generation settlement must retain its terminal request");
    assert!(matches!(
        terminal.status(),
        RequestStatus::Failed(failure)
            if failure.kind() == crate::request::NavigationFailureKind::AuthorityLost
    ));
    assert_eq!(
        terminal
            .trace()
            .iter()
            .filter(|event| event.kind() == NavigationTraceEventKind::RequestTerminal)
            .count(),
        1
    );

    assert_eq!(
        (
            source_terminal_snapshot,
            host_terminal_snapshot,
            generation_terminal_snapshot,
        ),
        (
            source_owner_snapshot,
            host_owner_snapshot,
            generation_owner_snapshot,
        ),
        "each terminal must retain its real cause, expected/observed source mapping, and complete expected/observed baseline"
    );
}

fn rust_function_body<'a>(source: &'a str, signature: &str) -> &'a str {
    let start = source
        .find(signature)
        .unwrap_or_else(|| panic!("missing Rust function signature `{signature}`"));
    let open = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing body for Rust function `{signature}`"));
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[open..].iter().copied().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[open + 1..open + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust function `{signature}`")
}

#[test]
fn back_target_callback_tail_is_infallible_and_query_free() {
    let source = include_str!("../engine.rs");
    let install = rust_function_body(source, "fn install_prepared_back_target_start(");
    let prepare = rust_function_body(source, "fn prepare_back_target_start(");
    let mount_success = prepare
        .split_once("return match self.mount.issue(")
        .and_then(|(_, tail)| tail.split_once("Err(error)"))
        .map(|(success, _)| success)
        .expect("prepared target mount issue keeps explicit success and failure arms");
    let mut violations = Vec::new();

    for forbidden in [
        "self.records[record_index]",
        ".clone()",
        ".to_vec()",
        ".push(",
        ".position(",
        ".get(",
        "matcher.",
        "mount.",
        "history.",
        ".validate",
        "if ",
        ".expect(",
        ".unwrap(",
        "unreachable!(",
    ] {
        if install.contains(forbidden) {
            violations.push(format!("callback tail contains `{forbidden}`"));
        }
    }
    if !install.contains("self.records = records") {
        violations.push(
            "callback tail does not install one prebuilt whole records replacement".to_owned(),
        );
    }
    for forbidden in [
        ".clone()",
        ".to_vec()",
        ".push(",
        "matcher.",
        ".position(",
        ".validate",
        ".expect(",
        ".unwrap(",
    ] {
        if mount_success.contains(forbidden) {
            violations.push(format!(
                "mount issue success performs late preparation `{forbidden}`"
            ));
        }
    }

    assert!(
        violations.is_empty(),
        "all fallible or allocating work must close before retirement: {violations:?}"
    );
}

#[test]
fn back_target_receiver_mismatch_calls_zero_and_exact_receiver_calls_once() {
    for slot in [
        BackTargetBusyReceiverSlot::Action,
        BackTargetBusyReceiverSlot::Current,
        BackTargetBusyReceiverSlot::PendingNoTargetBack,
        BackTargetBusyReceiverSlot::PendingBackNoTargetAuthority,
        BackTargetBusyReceiverSlot::CurrentHistoryCapability,
        BackTargetBusyReceiverSlot::PendingHistoryPreparationError,
        BackTargetBusyReceiverSlot::PreparedPublicationAuthority,
        BackTargetBusyReceiverSlot::CurrentRequest,
    ] {
        assert_back_target_busy_receiver_calls_zero(slot);
    }

    let mut frame_task = confirmed_engine();
    settle_push(
        &mut frame_task,
        RouteLocation::new("/").with_fragment("back-target"),
    );
    settle_changed_history_push(
        &mut frame_task,
        RouteLocation::new("/").with_fragment("back-source"),
    );
    assert_back_target_receiver_fixture(frame_task, ExpectedBackTargetResumeAction::FrameTask);

    let mut commit = confirmed_engine();
    let duplicate = RouteLocation::new("/");
    settle_push(&mut commit, duplicate.clone());
    settle_push(&mut commit, duplicate);
    assert_back_target_receiver_fixture(commit, ExpectedBackTargetResumeAction::Commit);

    assert_back_target_receiver_fixture(
        nested_mount_back_fixture(),
        ExpectedBackTargetResumeAction::MountRequest,
    );

    let mut exhausted = nested_mount_back_fixture();
    let owner = take_verified_back_target(&mut exhausted);
    let owner = assert_back_target_wrong_receiver_calls_zero(owner);
    exhausted.inner.testing_exhaust_mount_sequence_counter();
    let callback_calls = std::cell::Cell::new(0);
    let outcome = exhausted.resume_back_target_with_retirement(owner, || {
        callback_calls.set(callback_calls.get() + 1);
    });
    assert_eq!(callback_calls.get(), 1);
    assert!(matches!(
        outcome,
        BackTargetCoreResumeOutcome::Resumed(BackTargetStart::FailureCleanup(_))
    ));

    let mut permanent = confirmed_engine();
    settle_push(
        &mut permanent,
        RouteLocation::new("/").with_fragment("permanent-target"),
    );
    settle_changed_history_push(
        &mut permanent,
        RouteLocation::new("/").with_fragment("permanent-source"),
    );
    let owner = take_verified_back_target(&mut permanent);
    let owner = assert_back_target_wrong_receiver_calls_zero(owner);
    settle_changed_history_push(
        &mut permanent,
        RouteLocation::new("/").with_fragment("post-resolution-source-drift"),
    );
    let before = permanent.inner.testing_snapshot();
    let callback_calls = std::cell::Cell::new(0);
    let outcome = permanent.resume_back_target_with_retirement(owner, || {
        callback_calls.set(callback_calls.get() + 1);
    });
    assert_eq!(callback_calls.get(), 1);
    assert!(matches!(outcome, BackTargetCoreResumeOutcome::Permanent(_)));
    assert_eq!(
        permanent.inner.testing_snapshot(),
        before,
        "source drift must be classified before matcher/reconciliation writes"
    );
    assert!(
        permanent.action().is_none(),
        "typed permanent source drift must not install current work or an action"
    );
}

#[test]
fn back_target_execution_pairing_mismatch_freezes_expected_task_and_observed_current() {
    let (mut exact, history, continuation, task) = take_back_target_driver_frame_task();
    let task_identity = task.inner.identity().clone();
    assert!(
        exact.testing_drift_current_frame_task_identity(),
        "the fixture must drift the real current frame-task receiver"
    );
    let before = exact.inner.testing_snapshot();

    let mismatch = match exact.validate_back_target_execution_pairing(
        BackTargetExecutionOwnerRef::Driving {
            history: &history,
            continuation: &continuation,
        },
        BackTargetPhysicalOwnerRef::FrameTask(&task),
    ) {
        BackTargetExecutionPairingOutcome::Mismatch(mismatch) => mismatch,
        BackTargetExecutionPairingOutcome::Matched => {
            panic!("the drifted current receiver must not match the exact task")
        }
    };

    assert_eq!(
        exact.inner.testing_snapshot(),
        before,
        "execution pairing mismatch must be a semantic zero-write"
    );
    match mismatch.inner {
        CorePreparationReceiverMismatchProjection::Execution { expected, observed } => {
            assert_eq!(
                expected.physical,
                crate::engine::CoreBackTargetReceiverActionProjection::FrameTask(
                    task_identity.clone()
                )
            );
            assert_ne!(
                Some(&task_identity),
                observed.current.as_ref(),
                "the projection must retain the distinct expected task and observed current"
            );
        }
        CorePreparationReceiverMismatchProjection::Scope { .. }
        | CorePreparationReceiverMismatchProjection::LogicalZero { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetReady(_)
        | CorePreparationReceiverMismatchProjection::BackNoTargetCompletion { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityBegin { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityCompletion { .. }
        | CorePreparationReceiverMismatchProjection::Continuation { .. }
        | CorePreparationReceiverMismatchProjection::Applied { .. }
        | CorePreparationReceiverMismatchProjection::DriverFailureCleanup { .. }
        | CorePreparationReceiverMismatchProjection::DriverFallback { .. }
        | CorePreparationReceiverMismatchProjection::DriverTerminal { .. } => {
            panic!("target execution mismatch must use its tagged expected/observed projection")
        }
    }
}

#[test]
fn back_target_ready_wrong_receiver_freezes_actual_receiver_state() {
    let (_exact, _history, capacity, _task) = take_back_target_driver_frame_task();
    let expected_scope = capacity.inner.scope.clone();
    let boundary = capacity.preparation_boundary_scope();
    let mut foreign = confirmed_engine();
    let before = foreign.inner.testing_snapshot();

    let (capacity, mismatch) = match foreign.accept_back_target_ready(capacity, boundary) {
        BackTargetPreparationAcceptance::Mismatch { capacity, mismatch } => (capacity, mismatch),
        BackTargetPreparationAcceptance::Matched(_) => {
            panic!("a foreign continuation receiver must not accept the exact capacity")
        }
    };
    assert_eq!(
        foreign.inner.testing_snapshot(),
        before,
        "wrong-receiver classification must be a semantic zero-write"
    );
    assert_eq!(capacity.inner.scope, expected_scope);

    match mismatch.inner {
        CorePreparationReceiverMismatchProjection::Continuation { expected, observed } => {
            assert_eq!(&expected.scope, &expected_scope);
            assert!(expected.commit.is_none());
            assert!(
                !expected.scope.matches_engine_scope(
                    observed.scope.world,
                    observed.scope.router,
                    observed.scope.history,
                ),
                "the observed engine scope must be the actual foreign receiver"
            );
            assert!(observed.history.is_none());
            assert!(observed.current.is_none());
            assert_eq!(
                observed.action,
                crate::engine::CoreBackTargetReceiverActionProjection::Missing
            );
            assert_eq!(
                observed.stage,
                crate::engine::CoreBackTargetReceiverStageProjection::Missing
            );
        }
        CorePreparationReceiverMismatchProjection::Scope { .. }
        | CorePreparationReceiverMismatchProjection::LogicalZero { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetReady(_)
        | CorePreparationReceiverMismatchProjection::BackNoTargetCompletion { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityBegin { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityCompletion { .. }
        | CorePreparationReceiverMismatchProjection::Execution { .. }
        | CorePreparationReceiverMismatchProjection::Applied { .. }
        | CorePreparationReceiverMismatchProjection::DriverFailureCleanup { .. }
        | CorePreparationReceiverMismatchProjection::DriverFallback { .. }
        | CorePreparationReceiverMismatchProjection::DriverTerminal { .. } => {
            panic!("wrong receiver must return its typed continuation observation")
        }
    }
}

#[test]
fn back_target_commit_preparation_drift_freezes_actual_receiver_state() {
    let (mut engine, history, capacity, task) = take_back_target_driver_frame_task();
    let (capacity, ticket) = match engine.report_back_target_applied(
        &history,
        capacity,
        task,
        BackTargetAppliedReport::LegacyLeaf,
    ) {
        BackTargetAppliedReportOutcome::Commit { capacity, ticket } => (capacity, ticket),
        BackTargetAppliedReportOutcome::MountRequest { .. }
        | BackTargetAppliedReportOutcome::FailureCleanup(_)
        | BackTargetAppliedReportOutcome::Mismatch { .. } => {
            panic!("the exact leaf report must advance to one commit ticket")
        }
    };
    let boundary = capacity.preparation_boundary_scope();
    let owner = match engine.accept_back_target_ready(capacity, boundary) {
        BackTargetPreparationAcceptance::Matched(owner) => owner,
        BackTargetPreparationAcceptance::Mismatch { .. } => {
            panic!("the unchanged commit receiver must accept its continuation capacity")
        }
    };
    let expected_scope = owner.inner.binding.scope.clone();
    let expected_current = ticket.inner.identity().clone();
    engine.testing_invalidate_commit_action();
    let before = engine.inner.testing_snapshot();

    let (owner, manifest, mismatch) =
        match engine.prepare_back_target_commit(owner, &ticket, CleanupManifest::empty()) {
            BackTargetCommitPreparationOutcome::Mismatch {
                owner,
                manifest,
                mismatch,
            } => (owner, manifest, mismatch),
            BackTargetCommitPreparationOutcome::Validated(_)
            | BackTargetCommitPreparationOutcome::PreparationFailed(_) => {
                panic!("the drifted commit receiver must retain the whole preparation input")
            }
        };
    assert_eq!(
        engine.inner.testing_snapshot(),
        before,
        "commit receiver drift must be classified before preparation writes"
    );
    assert_eq!(owner.inner.binding.scope, expected_scope);
    assert!(manifest.logical_roots.is_empty());
    assert_eq!(manifest.manifest_digest, 0);
    assert_eq!(manifest.obligation_count, 0);

    match mismatch.inner {
        CorePreparationReceiverMismatchProjection::Continuation { expected, observed } => {
            assert_eq!(&expected.scope, &expected_scope);
            assert_eq!(expected.commit.as_ref(), Some(&expected_current));
            assert!(expected.scope.matches_engine_scope(
                observed.scope.world,
                observed.scope.router,
                observed.scope.history,
            ));
            assert_eq!(observed.history.as_ref(), Some(&history.inner));
            assert!(
                expected
                    .scope
                    .matches_execution(observed.history.as_ref().unwrap())
            );
            assert_eq!(observed.current.as_ref(), Some(&expected_current));
            assert_eq!(
                observed.action,
                crate::engine::CoreBackTargetReceiverActionProjection::Missing
            );
            assert_eq!(
                observed.stage,
                crate::engine::CoreBackTargetReceiverStageProjection::Applying
            );
        }
        CorePreparationReceiverMismatchProjection::Scope { .. }
        | CorePreparationReceiverMismatchProjection::LogicalZero { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetReady(_)
        | CorePreparationReceiverMismatchProjection::BackNoTargetCompletion { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityBegin { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityCompletion { .. }
        | CorePreparationReceiverMismatchProjection::Execution { .. }
        | CorePreparationReceiverMismatchProjection::Applied { .. }
        | CorePreparationReceiverMismatchProjection::DriverFailureCleanup { .. }
        | CorePreparationReceiverMismatchProjection::DriverFallback { .. }
        | CorePreparationReceiverMismatchProjection::DriverTerminal { .. } => {
            panic!("commit receiver drift must return typed continuation evidence")
        }
    }
}

#[test]
fn back_target_commit_preparation_ambient_action_drift_is_typed_and_zero_write() {
    let (mut engine, history, capacity, task) = take_back_target_driver_frame_task();
    let ambient_identity = task.inner.identity().clone();
    let ambient_action = CoreEngineAction::FrameTask(task.inner.testing_duplicate());
    let (capacity, ticket) = match engine.report_back_target_applied(
        &history,
        capacity,
        task,
        BackTargetAppliedReport::LegacyLeaf,
    ) {
        BackTargetAppliedReportOutcome::Commit { capacity, ticket } => (capacity, ticket),
        BackTargetAppliedReportOutcome::MountRequest { .. }
        | BackTargetAppliedReportOutcome::FailureCleanup(_)
        | BackTargetAppliedReportOutcome::Mismatch { .. } => {
            panic!("the exact leaf report must advance to one commit ticket")
        }
    };
    let logical_roots = engine
        .reconciliation_projection_for_commit(&ticket)
        .unwrap()
        .leaving()
        .map(|leaving| leaving.version().clone())
        .collect::<Vec<_>>();
    let obligation_count = logical_roots.len();
    let manifest = CleanupManifest::new(logical_roots, 0x414d_4249_454e_54, obligation_count);
    let boundary = capacity.preparation_boundary_scope();
    let owner = match engine.accept_back_target_ready(capacity, boundary) {
        BackTargetPreparationAcceptance::Matched(owner) => owner,
        BackTargetPreparationAcceptance::Mismatch { .. } => {
            panic!("the unchanged commit receiver must accept its continuation capacity")
        }
    };
    let expected_scope = owner.inner.binding.scope.clone();
    let expected_commit = ticket.inner.identity().clone();
    engine.inner.restore_action(ambient_action);
    let before = engine.inner.testing_snapshot();

    let (owner, manifest, mismatch) =
        match engine.prepare_back_target_commit(owner, &ticket, manifest) {
            BackTargetCommitPreparationOutcome::Mismatch {
                owner,
                manifest,
                mismatch,
            } => (owner, manifest, mismatch),
            BackTargetCommitPreparationOutcome::Validated(_)
            | BackTargetCommitPreparationOutcome::PreparationFailed(_) => {
                panic!("ambient action drift must be rejected by the continuation receiver")
            }
        };
    assert_eq!(
        engine.inner.testing_snapshot(),
        before,
        "ambient action drift must be a semantic zero-write"
    );
    assert_eq!(owner.inner.binding.scope, expected_scope);
    assert_eq!(manifest.obligation_count, obligation_count);
    match mismatch.inner {
        CorePreparationReceiverMismatchProjection::Continuation { expected, observed } => {
            assert_eq!(&expected.scope, &expected_scope);
            assert_eq!(expected.commit.as_ref(), Some(&expected_commit));
            assert!(expected.scope.matches_engine_scope(
                observed.scope.world,
                observed.scope.router,
                observed.scope.history,
            ));
            assert_eq!(observed.history.as_ref(), Some(&history.inner));
            assert_eq!(observed.current.as_ref(), Some(&expected_commit));
            assert_eq!(
                observed.action,
                crate::engine::CoreBackTargetReceiverActionProjection::FrameTask(ambient_identity)
            );
            assert_eq!(
                observed.stage,
                crate::engine::CoreBackTargetReceiverStageProjection::ReadyToCommit
            );
        }
        CorePreparationReceiverMismatchProjection::Scope { .. }
        | CorePreparationReceiverMismatchProjection::LogicalZero { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetReady(_)
        | CorePreparationReceiverMismatchProjection::BackNoTargetCompletion { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityBegin { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityCompletion { .. }
        | CorePreparationReceiverMismatchProjection::Execution { .. }
        | CorePreparationReceiverMismatchProjection::Applied { .. }
        | CorePreparationReceiverMismatchProjection::DriverFailureCleanup { .. }
        | CorePreparationReceiverMismatchProjection::DriverFallback { .. }
        | CorePreparationReceiverMismatchProjection::DriverTerminal { .. } => {
            panic!("ambient action drift must return typed continuation evidence")
        }
    }
}

#[test]
fn back_target_applied_same_engine_task_drift_is_zero_write_and_returns_whole_input() {
    let (mut engine, history, capacity, task) = take_back_target_driver_frame_task();
    let expected_scope = capacity.inner.scope.clone();
    let expected_task = task.inner.identity().clone();
    assert!(
        engine.testing_drift_current_frame_task_identity(),
        "the fixture must drift only the real current frame-task receiver"
    );
    let before = engine.inner.testing_snapshot();

    let outcome = engine.report_back_target_applied(
        &history,
        capacity,
        task,
        BackTargetAppliedReport::LegacyLeaf,
    );
    assert_eq!(
        engine.inner.testing_snapshot(),
        before,
        "same-engine task drift must be rejected before applied-report mutation"
    );

    let (capacity, task, report, mismatch) = match outcome {
        BackTargetAppliedReportOutcome::Mismatch {
            capacity,
            task,
            report,
            mismatch,
        } => (capacity, task, report, mismatch),
        BackTargetAppliedReportOutcome::MountRequest { .. }
        | BackTargetAppliedReportOutcome::Commit { .. }
        | BackTargetAppliedReportOutcome::FailureCleanup(_) => {
            panic!("same-engine task drift must return the whole atomic applied input")
        }
    };
    assert_eq!(capacity.inner.scope, expected_scope);
    assert_eq!(task.inner.identity(), &expected_task);
    assert!(matches!(report, BackTargetAppliedReport::LegacyLeaf));
    assert!(matches!(
        mismatch.inner,
        CorePreparationReceiverMismatchProjection::Execution { .. }
    ));
}

#[test]
fn back_target_applied_rejects_same_engine_ambient_action_collision_before_mutation() {
    let (mut engine, history, capacity, task) = take_back_target_driver_frame_task();
    let expected_scope = capacity.inner.scope.clone();
    let expected_task = task.inner.identity().clone();
    engine
        .inner
        .restore_action(CoreEngineAction::FrameTask(task.inner.testing_duplicate()));
    let before = engine.inner.testing_snapshot();

    let outcome = engine.report_back_target_applied(
        &history,
        capacity,
        task,
        BackTargetAppliedReport::LegacyLeaf,
    );
    assert_eq!(
        engine.inner.testing_snapshot(),
        before,
        "an occupied ambient action slot must be rejected before report mutation or action loss"
    );

    let (capacity, task, report, mismatch) = match outcome {
        BackTargetAppliedReportOutcome::Mismatch {
            capacity,
            task,
            report,
            mismatch,
        } => (capacity, task, report, mismatch),
        BackTargetAppliedReportOutcome::MountRequest { .. }
        | BackTargetAppliedReportOutcome::Commit { .. }
        | BackTargetAppliedReportOutcome::FailureCleanup(_) => {
            panic!("an occupied ambient action slot must return the whole applied input")
        }
    };
    assert_eq!(capacity.inner.scope, expected_scope);
    assert_eq!(task.inner.identity(), &expected_task);
    assert!(matches!(report, BackTargetAppliedReport::LegacyLeaf));
    assert!(matches!(
        mismatch.inner,
        CorePreparationReceiverMismatchProjection::Execution { .. }
    ));
}

#[test]
fn back_target_applied_invalid_nested_legacy_report_returns_tagged_evidence_and_whole_input() {
    let (mut engine, history, capacity, task) = take_back_target_nested_parent_frame_task();
    let expected_scope = capacity.inner.scope.clone();
    let expected_task = task.inner.identity().clone();
    let expected_child_outlet = engine
        .expected_child_outlet(&task)
        .expect("the exact task must remain a live report receiver")
        .expect("the nested parent must require one child outlet");
    let before = engine.inner.testing_snapshot();

    let outcome = engine.report_back_target_applied(
        &history,
        capacity,
        task,
        BackTargetAppliedReport::LegacyLeaf,
    );
    assert_eq!(
        engine.inner.testing_snapshot(),
        before,
        "invalid LegacyLeaf input must be rejected before applied-report mutation"
    );

    let (capacity, task, report, mismatch) = match outcome {
        BackTargetAppliedReportOutcome::Mismatch {
            capacity,
            task,
            report,
            mismatch,
        } => (capacity, task, report, mismatch),
        BackTargetAppliedReportOutcome::MountRequest { .. }
        | BackTargetAppliedReportOutcome::Commit { .. }
        | BackTargetAppliedReportOutcome::FailureCleanup(_) => {
            panic!("invalid LegacyLeaf input must return the whole atomic applied input")
        }
    };
    assert_eq!(capacity.inner.scope, expected_scope);
    assert_eq!(task.inner.identity(), &expected_task);
    assert!(matches!(report, BackTargetAppliedReport::LegacyLeaf));
    match mismatch.inner {
        CorePreparationReceiverMismatchProjection::Applied { expected, observed } => {
            assert_eq!(
                expected.report,
                crate::engine::CoreBackTargetAppliedReportProjection::LegacyLeaf
            );
            assert_eq!(observed.next_outlet, Some(expected_child_outlet));
        }
        CorePreparationReceiverMismatchProjection::Scope { .. }
        | CorePreparationReceiverMismatchProjection::LogicalZero { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetReady(_)
        | CorePreparationReceiverMismatchProjection::BackNoTargetCompletion { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityBegin { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityCompletion { .. }
        | CorePreparationReceiverMismatchProjection::Continuation { .. }
        | CorePreparationReceiverMismatchProjection::Execution { .. }
        | CorePreparationReceiverMismatchProjection::DriverFailureCleanup { .. }
        | CorePreparationReceiverMismatchProjection::DriverFallback { .. }
        | CorePreparationReceiverMismatchProjection::DriverTerminal { .. } => {
            panic!("invalid applied input must use its tagged expected/observed projection")
        }
    }
}

#[test]
fn back_target_driver_report_wrong_receiver_is_zero_write_and_returns_exact_inputs() {
    let (mut exact, history, continuation, task) = take_back_target_driver_frame_task();
    let task_identity = task.inner.identity().clone();
    let mut foreign = confirmed_engine();
    let foreign_before = foreign.inner.testing_snapshot();

    let (continuation, task, mismatch) = match foreign.report_back_target_failed(
        &history,
        continuation,
        task,
        ViewFailureKind::Build,
        "wrong report receiver must return the exact inputs",
        BackTargetDriverFailureReportMode::Normal,
    ) {
        BackTargetDriverFailureReportOutcome::Mismatch {
            capacity,
            task,
            mismatch,
        } => (capacity, task, mismatch),
        BackTargetDriverFailureReportOutcome::Reported(_) => {
            panic!("a foreign report receiver must not consume the exact inputs")
        }
    };
    assert_eq!(
        foreign.inner.testing_snapshot(),
        foreign_before,
        "the foreign report receiver must be a semantic zero-write"
    );
    match mismatch.inner {
        CorePreparationReceiverMismatchProjection::Execution { expected, observed } => {
            assert_eq!(
                expected.physical,
                crate::engine::CoreBackTargetReceiverActionProjection::FrameTask(task_identity)
            );
            assert!(
                observed.current.is_none(),
                "the foreign receiver must freeze its absent current task"
            );
        }
        CorePreparationReceiverMismatchProjection::Scope { .. }
        | CorePreparationReceiverMismatchProjection::LogicalZero { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetReady(_)
        | CorePreparationReceiverMismatchProjection::BackNoTargetCompletion { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityBegin { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityCompletion { .. }
        | CorePreparationReceiverMismatchProjection::Continuation { .. }
        | CorePreparationReceiverMismatchProjection::Applied { .. }
        | CorePreparationReceiverMismatchProjection::DriverFailureCleanup { .. }
        | CorePreparationReceiverMismatchProjection::DriverFallback { .. }
        | CorePreparationReceiverMismatchProjection::DriverTerminal { .. } => {
            panic!("target report mismatch must retain execution receiver facts")
        }
    }

    let outcome = match exact.report_back_target_failed(
        &history,
        continuation,
        task,
        ViewFailureKind::Build,
        "returned report inputs must remain exact",
        BackTargetDriverFailureReportMode::Normal,
    ) {
        BackTargetDriverFailureReportOutcome::Reported(outcome) => outcome,
        BackTargetDriverFailureReportOutcome::Mismatch { .. } => {
            panic!("the returned capacity and task must remain exact for their original receiver")
        }
    };
    assert!(matches!(
        &outcome,
        BackTargetDriverFailureCoreOutcome::Fallback(_)
    ));
    let exact_before_consume = exact.inner.testing_snapshot();
    assert!(matches!(
        exact.consume_back_target_driver_failure(outcome),
        BackTargetDriverFailureConsumeOutcome::FallbackReleased
    ));
    assert_eq!(
        exact.inner.testing_snapshot(),
        exact_before_consume,
        "exact consumption must leave the installed fallback action engine-held"
    );
}

#[test]
fn back_target_driver_consume_wrong_receiver_is_zero_write_and_returns_whole_owner() {
    let (mut exact, history, continuation, task) = take_back_target_driver_frame_task();
    let outcome = match exact.report_back_target_failed(
        &history,
        continuation,
        task,
        ViewFailureKind::Apply,
        "exact report must create one whole fallback owner",
        BackTargetDriverFailureReportMode::Normal,
    ) {
        BackTargetDriverFailureReportOutcome::Reported(outcome) => outcome,
        BackTargetDriverFailureReportOutcome::Mismatch { .. } => {
            panic!("the exact report receiver must match")
        }
    };
    assert!(matches!(
        &outcome,
        BackTargetDriverFailureCoreOutcome::Fallback(_)
    ));

    let mut foreign = confirmed_engine();
    let foreign_before = foreign.inner.testing_snapshot();
    let outcome = match foreign.consume_back_target_driver_failure(outcome) {
        BackTargetDriverFailureConsumeOutcome::Mismatch { owner, mismatch: _ } => owner,
        BackTargetDriverFailureConsumeOutcome::FailureCleanup(_)
        | BackTargetDriverFailureConsumeOutcome::FallbackReleased
        | BackTargetDriverFailureConsumeOutcome::Terminal(_) => {
            panic!("a foreign consumer must return the whole Core owner")
        }
    };
    assert_eq!(
        foreign.inner.testing_snapshot(),
        foreign_before,
        "the foreign consumer must be a semantic zero-write"
    );
    assert!(matches!(
        &outcome,
        BackTargetDriverFailureCoreOutcome::Fallback(_)
    ));

    let exact_before_consume = exact.inner.testing_snapshot();
    assert!(matches!(
        exact.consume_back_target_driver_failure(outcome),
        BackTargetDriverFailureConsumeOutcome::FallbackReleased
    ));
    assert_eq!(
        exact.inner.testing_snapshot(),
        exact_before_consume,
        "the returned whole owner must remain consumable without taking the fallback action"
    );
}

#[test]
fn back_target_driver_consume_wrong_receiver_uses_tagged_expected_observed_projection() {
    let (mut exact, history, continuation, task) = take_back_target_driver_frame_task();
    let outcome = match exact.report_back_target_failed(
        &history,
        continuation,
        task,
        ViewFailureKind::Apply,
        "exact report must create one whole fallback owner",
        BackTargetDriverFailureReportMode::Normal,
    ) {
        BackTargetDriverFailureReportOutcome::Reported(outcome) => outcome,
        BackTargetDriverFailureReportOutcome::Mismatch { .. } => {
            panic!("the exact report receiver must match")
        }
    };
    assert!(matches!(
        &outcome,
        BackTargetDriverFailureCoreOutcome::Fallback(_)
    ));

    let mut foreign = confirmed_engine();
    let before = foreign.inner.testing_snapshot();
    let (outcome, mismatch) = match foreign.consume_back_target_driver_failure(outcome) {
        BackTargetDriverFailureConsumeOutcome::Mismatch { owner, mismatch } => (owner, mismatch),
        BackTargetDriverFailureConsumeOutcome::FailureCleanup(_)
        | BackTargetDriverFailureConsumeOutcome::FallbackReleased
        | BackTargetDriverFailureConsumeOutcome::Terminal(_) => {
            panic!("a foreign consumer must return the whole fallback owner")
        }
    };
    assert_eq!(
        foreign.inner.testing_snapshot(),
        before,
        "fallback receiver mismatch must be a semantic zero-write"
    );
    match mismatch.inner {
        CorePreparationReceiverMismatchProjection::DriverFallback { expected, observed } => {
            assert_ne!(
                expected.action, observed.action,
                "the mismatch must retain expected and observed action facts"
            );
        }
        CorePreparationReceiverMismatchProjection::Scope { .. }
        | CorePreparationReceiverMismatchProjection::LogicalZero { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetReady(_)
        | CorePreparationReceiverMismatchProjection::BackNoTargetCompletion { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityBegin { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityCompletion { .. }
        | CorePreparationReceiverMismatchProjection::Continuation { .. }
        | CorePreparationReceiverMismatchProjection::Execution { .. }
        | CorePreparationReceiverMismatchProjection::Applied { .. }
        | CorePreparationReceiverMismatchProjection::DriverFailureCleanup { .. }
        | CorePreparationReceiverMismatchProjection::DriverTerminal { .. } => {
            panic!("fallback mismatch must use its tagged expected/observed projection")
        }
    }

    let exact_before_consume = exact.inner.testing_snapshot();
    assert!(matches!(
        exact.consume_back_target_driver_failure(outcome),
        BackTargetDriverFailureConsumeOutcome::FallbackReleased
    ));
    assert_eq!(
        exact.inner.testing_snapshot(),
        exact_before_consume,
        "the returned whole fallback owner must remain exact"
    );
}

#[test]
fn back_target_mount_failure_returns_whole_inputs_to_wrong_receiver_then_finishes() {
    for after_mutation in [false, true] {
        let mut exact = nested_mount_back_fixture();
        let owner = take_verified_back_target(&mut exact);
        let BackTargetCoreResumeOutcome::Resumed(BackTargetStart::Ready(resume)) =
            exact.resume_back_target_with_retirement(owner, || {})
        else {
            panic!("nested Back must resume")
        };
        let (mount, _history, capacity) = resume
            .into_mount_request_parts()
            .unwrap_or_else(|_| panic!("retained parent must request its child mount"));
        let scope = capacity.inner.scope.clone();
        let failure = if after_mutation {
            let grant = exact.resolve_mount(mount).unwrap();
            exact
                .reject_mount_after_mutation(MountMutationArtifact::Grant(grant))
                .unwrap()
        } else {
            exact
                .reject_mount(mount, MountRejectionKind::MissingOutlet)
                .unwrap()
        };
        let receiver = format!("{:?}", failure.inner);
        let mut foreign = confirmed_engine();
        let before = foreign.inner.testing_snapshot();
        let (capacity, failure) = match foreign.finish_back_target_mount_failure(capacity, failure)
        {
            FinishBackTargetMountFailureOutcome::Mismatch {
                capacity, request, ..
            } => (capacity, request),
            FinishBackTargetMountFailureOutcome::Matched(_) => {
                panic!("foreign receiver consumed Back continuation")
            }
        };
        assert_eq!(foreign.inner.testing_snapshot(), before);
        assert_eq!(capacity.inner.scope, scope);
        assert_eq!(format!("{:?}", failure.inner), receiver);
        let before = exact.inner.testing_snapshot();
        let FinishBackTargetMountFailureOutcome::Matched(failure) =
            exact.finish_back_target_mount_failure(capacity, failure)
        else {
            panic!("original receiver must accept the returned owners")
        };
        assert_eq!(format!("{:?}", failure.inner), receiver);
        assert_eq!(exact.inner.testing_snapshot(), before);
        assert!(
            exact.action().is_none(),
            "no duplicate cleanup action may remain"
        );
    }
}

#[test]
fn back_target_driver_cleanup_wrong_receiver_uses_tagged_expected_observed_projection() {
    let (mut exact, history, continuation, task) = take_back_target_driver_frame_task();
    let outcome = match exact.report_back_target_failed(
        &history,
        continuation,
        task,
        ViewFailureKind::Apply,
        "physical residual must create one whole cleanup owner",
        BackTargetDriverFailureReportMode::PhysicalResidual,
    ) {
        BackTargetDriverFailureReportOutcome::Reported(outcome) => outcome,
        BackTargetDriverFailureReportOutcome::Mismatch { .. } => {
            panic!("the exact report receiver must match")
        }
    };
    assert!(matches!(
        &outcome,
        BackTargetDriverFailureCoreOutcome::FailureCleanup(_)
    ));

    let mut foreign = confirmed_engine();
    let before = foreign.inner.testing_snapshot();
    let (outcome, mismatch) = match foreign.consume_back_target_driver_failure(outcome) {
        BackTargetDriverFailureConsumeOutcome::Mismatch { owner, mismatch } => (owner, mismatch),
        BackTargetDriverFailureConsumeOutcome::FailureCleanup(_)
        | BackTargetDriverFailureConsumeOutcome::FallbackReleased
        | BackTargetDriverFailureConsumeOutcome::Terminal(_) => {
            panic!("a foreign consumer must return the whole cleanup owner")
        }
    };
    assert_eq!(
        foreign.inner.testing_snapshot(),
        before,
        "cleanup receiver mismatch must be a semantic zero-write"
    );
    match mismatch.inner {
        CorePreparationReceiverMismatchProjection::DriverFailureCleanup { expected, observed } => {
            assert_ne!(
                observed.stage,
                crate::engine::CoreBackTargetReceiverStageProjection::FailureCleanupManifestPending(
                    expected.request.receiver
                ),
                "the mismatch must retain the expected request and observed cleanup stage"
            );
        }
        CorePreparationReceiverMismatchProjection::Scope { .. }
        | CorePreparationReceiverMismatchProjection::LogicalZero { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetReady(_)
        | CorePreparationReceiverMismatchProjection::BackNoTargetCompletion { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityBegin { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityCompletion { .. }
        | CorePreparationReceiverMismatchProjection::Continuation { .. }
        | CorePreparationReceiverMismatchProjection::Execution { .. }
        | CorePreparationReceiverMismatchProjection::Applied { .. }
        | CorePreparationReceiverMismatchProjection::DriverFallback { .. }
        | CorePreparationReceiverMismatchProjection::DriverTerminal { .. } => {
            panic!("cleanup mismatch must use its tagged expected/observed projection")
        }
    }

    let exact_before_consume = exact.inner.testing_snapshot();
    assert!(matches!(
        exact.consume_back_target_driver_failure(outcome),
        BackTargetDriverFailureConsumeOutcome::FailureCleanup(_)
    ));
    assert_eq!(
        exact.inner.testing_snapshot(),
        exact_before_consume,
        "the returned whole cleanup owner must remain exact"
    );
}

#[test]
fn back_target_driver_terminal_wrong_receiver_uses_tagged_expected_observed_projection() {
    let (mut exact, history, continuation, task) = take_back_target_driver_frame_task();
    exact.testing_exhaust_reservation_counter(TestingReservationCounter::Transaction);
    let outcome = match exact.report_back_target_failed(
        &history,
        continuation,
        task,
        ViewFailureKind::Build,
        "fallback reservation exhaustion must create one terminal owner",
        BackTargetDriverFailureReportMode::Normal,
    ) {
        BackTargetDriverFailureReportOutcome::Reported(outcome) => outcome,
        BackTargetDriverFailureReportOutcome::Mismatch { .. } => {
            panic!("the exact report receiver must match")
        }
    };
    assert!(matches!(
        &outcome,
        BackTargetDriverFailureCoreOutcome::Terminal(_)
    ));

    let mut foreign = confirmed_engine();
    let before = foreign.inner.testing_snapshot();
    let (outcome, mismatch) = match foreign.consume_back_target_driver_failure(outcome) {
        BackTargetDriverFailureConsumeOutcome::Mismatch { owner, mismatch } => (owner, mismatch),
        BackTargetDriverFailureConsumeOutcome::FailureCleanup(_)
        | BackTargetDriverFailureConsumeOutcome::FallbackReleased
        | BackTargetDriverFailureConsumeOutcome::Terminal(_) => {
            panic!("a foreign consumer must return the whole terminal owner")
        }
    };
    assert_eq!(
        foreign.inner.testing_snapshot(),
        before,
        "terminal receiver mismatch must be a semantic zero-write"
    );
    match mismatch.inner {
        CorePreparationReceiverMismatchProjection::DriverTerminal { expected, observed } => {
            assert!(matches!(
                expected.status,
                crate::engine::CoreBackTargetDriverTerminalExpectedStatus::Failed
            ));
            assert!(matches!(
                observed.request,
                crate::engine::CoreBackTargetDriverTerminalObservedRequestProjection::Unknown {
                    request,
                    ..
                } if request == expected.request
            ));
        }
        CorePreparationReceiverMismatchProjection::Scope { .. }
        | CorePreparationReceiverMismatchProjection::LogicalZero { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetReady(_)
        | CorePreparationReceiverMismatchProjection::BackNoTargetCompletion { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityBegin { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityCompletion { .. }
        | CorePreparationReceiverMismatchProjection::Continuation { .. }
        | CorePreparationReceiverMismatchProjection::Execution { .. }
        | CorePreparationReceiverMismatchProjection::Applied { .. }
        | CorePreparationReceiverMismatchProjection::DriverFailureCleanup { .. }
        | CorePreparationReceiverMismatchProjection::DriverFallback { .. } => {
            panic!("terminal mismatch must use its tagged expected/observed projection")
        }
    }

    let exact_before_consume = exact.inner.testing_snapshot();
    assert!(matches!(
        exact.consume_back_target_driver_failure(outcome),
        BackTargetDriverFailureConsumeOutcome::Terminal(_)
    ));
    assert_eq!(
        exact.inner.testing_snapshot(),
        exact_before_consume,
        "the returned whole terminal owner must remain exact"
    );
}

#[test]
fn back_target_fallback_consume_rejects_same_engine_original_failure_drift() {
    let (mut engine, history, continuation, task) = take_back_target_driver_frame_task();
    let outcome = match engine.report_back_target_failed(
        &history,
        continuation,
        task,
        ViewFailureKind::Apply,
        "exact report must create one fallback attempt",
        BackTargetDriverFailureReportMode::Normal,
    ) {
        BackTargetDriverFailureReportOutcome::Reported(outcome) => outcome,
        BackTargetDriverFailureReportOutcome::Mismatch { .. } => {
            panic!("the exact report receiver must match")
        }
    };
    assert!(matches!(
        &outcome,
        BackTargetDriverFailureCoreOutcome::Fallback(_)
    ));
    assert!(
        engine.inner.testing_drift_current_fallback_failure(),
        "the seam must change only the current fallback attempt's original failure"
    );
    let before = engine.inner.testing_snapshot();

    let (outcome, mismatch) = match engine.consume_back_target_driver_failure(outcome) {
        BackTargetDriverFailureConsumeOutcome::Mismatch { owner, mismatch } => (owner, mismatch),
        BackTargetDriverFailureConsumeOutcome::FailureCleanup(_)
        | BackTargetDriverFailureConsumeOutcome::FallbackReleased
        | BackTargetDriverFailureConsumeOutcome::Terminal(_) => {
            panic!(
                "a same-engine fallback whose original failure drifted must retain the whole owner"
            )
        }
    };
    assert_eq!(
        engine.inner.testing_snapshot(),
        before,
        "fallback attempt mismatch must be a semantic zero-write"
    );
    assert!(matches!(
        &outcome,
        BackTargetDriverFailureCoreOutcome::Fallback(_)
    ));
    match mismatch.inner {
        CorePreparationReceiverMismatchProjection::DriverFallback { expected, observed } => {
            assert_eq!(
                expected.action, observed.action,
                "the action identity is deliberately unchanged"
            );
            assert_ne!(
                expected.attempt, observed.attempt,
                "the evidence must retain the changed fallback attempt fact"
            );
            assert_eq!(
                observed.stage,
                crate::engine::CoreBackTargetReceiverStageProjection::Applying
            );
        }
        CorePreparationReceiverMismatchProjection::Scope { .. }
        | CorePreparationReceiverMismatchProjection::LogicalZero { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetReady(_)
        | CorePreparationReceiverMismatchProjection::BackNoTargetCompletion { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityBegin { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityCompletion { .. }
        | CorePreparationReceiverMismatchProjection::Continuation { .. }
        | CorePreparationReceiverMismatchProjection::Execution { .. }
        | CorePreparationReceiverMismatchProjection::Applied { .. }
        | CorePreparationReceiverMismatchProjection::DriverFailureCleanup { .. }
        | CorePreparationReceiverMismatchProjection::DriverTerminal { .. } => {
            panic!("fallback attempt drift must use its tagged projection")
        }
    }
}

#[test]
fn back_target_cleanup_consume_freezes_same_engine_pending_request_drift() {
    let (mut engine, history, continuation, task) = take_back_target_driver_frame_task();
    let outcome = match engine.report_back_target_failed(
        &history,
        continuation,
        task,
        ViewFailureKind::Apply,
        "physical residual must create one cleanup request",
        BackTargetDriverFailureReportMode::PhysicalResidual,
    ) {
        BackTargetDriverFailureReportOutcome::Reported(outcome) => outcome,
        BackTargetDriverFailureReportOutcome::Mismatch { .. } => {
            panic!("the exact report receiver must match")
        }
    };
    assert!(matches!(
        &outcome,
        BackTargetDriverFailureCoreOutcome::FailureCleanup(_)
    ));
    assert!(
        engine
            .inner
            .testing_drift_failure_cleanup_manifest_request(),
        "the seam must change only the pending cleanup stage's expected request"
    );
    let before = engine.inner.testing_snapshot();

    let (outcome, mismatch) = match engine.consume_back_target_driver_failure(outcome) {
        BackTargetDriverFailureConsumeOutcome::Mismatch { owner, mismatch } => (owner, mismatch),
        BackTargetDriverFailureConsumeOutcome::FailureCleanup(_)
        | BackTargetDriverFailureConsumeOutcome::FallbackReleased
        | BackTargetDriverFailureConsumeOutcome::Terminal(_) => {
            panic!("a drifted pending cleanup request must retain the whole owner")
        }
    };
    assert_eq!(
        engine.inner.testing_snapshot(),
        before,
        "cleanup request mismatch must be a semantic zero-write"
    );
    assert!(matches!(
        &outcome,
        BackTargetDriverFailureCoreOutcome::FailureCleanup(_)
    ));
    match mismatch.inner {
        CorePreparationReceiverMismatchProjection::DriverFailureCleanup { expected, observed } => {
            assert_ne!(
                observed.stage,
                crate::engine::CoreBackTargetReceiverStageProjection::FailureCleanupManifestPending(
                    expected.request.receiver
                ),
                "the evidence must distinguish the owner request from the observed pending request"
            );
        }
        CorePreparationReceiverMismatchProjection::Scope { .. }
        | CorePreparationReceiverMismatchProjection::LogicalZero { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetReady(_)
        | CorePreparationReceiverMismatchProjection::BackNoTargetCompletion { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityBegin { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityCompletion { .. }
        | CorePreparationReceiverMismatchProjection::Continuation { .. }
        | CorePreparationReceiverMismatchProjection::Execution { .. }
        | CorePreparationReceiverMismatchProjection::Applied { .. }
        | CorePreparationReceiverMismatchProjection::DriverFallback { .. }
        | CorePreparationReceiverMismatchProjection::DriverTerminal { .. } => {
            panic!("cleanup request drift must use its tagged projection")
        }
    }
}

#[test]
fn back_target_terminal_consume_freezes_same_engine_retained_status_drift() {
    let (mut engine, history, continuation, task) = take_back_target_driver_frame_task();
    engine.testing_exhaust_reservation_counter(TestingReservationCounter::Transaction);
    let outcome = match engine.report_back_target_failed(
        &history,
        continuation,
        task,
        ViewFailureKind::Build,
        "fallback reservation exhaustion must create one terminal owner",
        BackTargetDriverFailureReportMode::Normal,
    ) {
        BackTargetDriverFailureReportOutcome::Reported(outcome) => outcome,
        BackTargetDriverFailureReportOutcome::Mismatch { .. } => {
            panic!("the exact report receiver must match")
        }
    };
    let request = match &outcome {
        BackTargetDriverFailureCoreOutcome::Terminal(owner) => owner.inner.request,
        BackTargetDriverFailureCoreOutcome::FailureCleanup(_)
        | BackTargetDriverFailureCoreOutcome::Fallback(_) => {
            panic!("the exhausted fallback reservation must produce Terminal")
        }
    };
    assert!(
        engine
            .inner
            .testing_drift_retained_terminal_request_status(request),
        "the seam must keep the terminal record retained and change only its observed status"
    );
    let before = engine.inner.testing_snapshot();

    let (outcome, mismatch) = match engine.consume_back_target_driver_failure(outcome) {
        BackTargetDriverFailureConsumeOutcome::Mismatch { owner, mismatch } => (owner, mismatch),
        BackTargetDriverFailureConsumeOutcome::FailureCleanup(_)
        | BackTargetDriverFailureConsumeOutcome::FallbackReleased
        | BackTargetDriverFailureConsumeOutcome::Terminal(_) => {
            panic!("a retained terminal record with status drift must return the whole owner")
        }
    };
    assert_eq!(
        engine.inner.testing_snapshot(),
        before,
        "terminal status mismatch must be a semantic zero-write"
    );
    assert!(matches!(
        &outcome,
        BackTargetDriverFailureCoreOutcome::Terminal(_)
    ));
    match mismatch.inner {
        CorePreparationReceiverMismatchProjection::DriverTerminal { expected, observed } => {
            assert_eq!(expected.request, request);
            assert!(matches!(
                expected.status,
                crate::engine::CoreBackTargetDriverTerminalExpectedStatus::Failed
            ));
            assert!(matches!(
                observed.request,
                crate::engine::CoreBackTargetDriverTerminalObservedRequestProjection::Retained {
                    request: observed_request,
                    status: RequestStatus::Queued,
                } if observed_request == request
            ));
        }
        CorePreparationReceiverMismatchProjection::Scope { .. }
        | CorePreparationReceiverMismatchProjection::LogicalZero { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetReady(_)
        | CorePreparationReceiverMismatchProjection::BackNoTargetCompletion { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityBegin { .. }
        | CorePreparationReceiverMismatchProjection::BackNoTargetAuthorityCompletion { .. }
        | CorePreparationReceiverMismatchProjection::Continuation { .. }
        | CorePreparationReceiverMismatchProjection::Execution { .. }
        | CorePreparationReceiverMismatchProjection::Applied { .. }
        | CorePreparationReceiverMismatchProjection::DriverFailureCleanup { .. }
        | CorePreparationReceiverMismatchProjection::DriverFallback { .. } => {
            panic!("terminal status drift must use its tagged projection")
        }
    }
}

#[test]
fn back_target_mount_pairing_evidence_changes_with_same_request_token_fact() {
    let mut engine = nested_mount_back_fixture();
    let owner = take_verified_back_target(&mut engine);
    let resume = match engine.resume_back_target_with_retirement(owner, || {}) {
        BackTargetCoreResumeOutcome::Resumed(BackTargetStart::Ready(resume)) => resume,
        BackTargetCoreResumeOutcome::Resumed(BackTargetStart::FailureCleanup(_)) => {
            panic!("the live nested mount must resume with one MountRequest")
        }
        BackTargetCoreResumeOutcome::Permanent(_) => {
            panic!("the unchanged nested target must not become permanent")
        }
        BackTargetCoreResumeOutcome::Mismatch { .. } => {
            panic!("the exact nested target receiver must match")
        }
    };
    let (mut action, history, continuation) = resume.into_parts();
    let BackTargetResumeAction::MountRequest(request) = &mut action else {
        panic!("the nested fixture must return a MountRequest")
    };
    request.inner.testing_advance_token_binding();
    let before = engine.inner.testing_snapshot();

    let first = match engine.validate_back_target_execution_pairing(
        BackTargetExecutionOwnerRef::Driving {
            history: &history,
            continuation: &continuation,
        },
        BackTargetPhysicalOwnerRef::ResumeAction(&action),
    ) {
        BackTargetExecutionPairingOutcome::Mismatch(mismatch) => mismatch.inner,
        BackTargetExecutionPairingOutcome::Matched => {
            panic!("the first drifted mount token must fail the real receiver predicate")
        }
    };
    assert_eq!(
        engine.inner.testing_snapshot(),
        before,
        "mount-token pairing mismatch must be a semantic zero-write"
    );

    let BackTargetResumeAction::MountRequest(request) = &mut action else {
        unreachable!("the action variant was already established")
    };
    request.inner.testing_advance_token_binding();
    let second = match engine.validate_back_target_execution_pairing(
        BackTargetExecutionOwnerRef::Driving {
            history: &history,
            continuation: &continuation,
        },
        BackTargetPhysicalOwnerRef::ResumeAction(&action),
    ) {
        BackTargetExecutionPairingOutcome::Mismatch(mismatch) => mismatch.inner,
        BackTargetExecutionPairingOutcome::Matched => {
            panic!("the second drifted mount token must fail the real receiver predicate")
        }
    };
    assert_eq!(
        engine.inner.testing_snapshot(),
        before,
        "repeated mount-token inspection must remain zero-write"
    );
    assert_ne!(
        first, second,
        "exact mismatch evidence must change when the sole drifted mount-token fact changes"
    );
}

#[test]
fn back_target_resume_action_follows_real_reconciliation() {
    let mut frame_task = confirmed_engine();
    settle_push(
        &mut frame_task,
        RouteLocation::new("/").with_fragment("frame-target"),
    );
    settle_changed_history_push(
        &mut frame_task,
        RouteLocation::new("/").with_fragment("frame-source"),
    );
    let owner = take_verified_back_target(&mut frame_task);
    let resume = match frame_task.resume_back_target_with_retirement(owner, || {}) {
        BackTargetCoreResumeOutcome::Resumed(BackTargetStart::Ready(resume)) => resume,
        BackTargetCoreResumeOutcome::Resumed(BackTargetStart::FailureCleanup(_)) => {
            panic!("a non-exhausted direct entering target must not enter failure cleanup")
        }
        BackTargetCoreResumeOutcome::Permanent(_) => {
            panic!("an unchanged nonzero-entering target must resume")
        }
        BackTargetCoreResumeOutcome::Mismatch { .. } => {
            panic!("the exact nonzero-entering target receiver must match")
        }
    };
    let (action, _execution, _continuation) = resume.into_parts();
    assert!(matches!(action, BackTargetResumeAction::FrameTask(_)));

    let mut commit = confirmed_nested_engine();
    let duplicate = RouteLocation::new("/");
    settle_push(&mut commit, duplicate.clone());
    settle_push(&mut commit, duplicate);
    let before = commit.inner.testing_next_frame_identities();
    let owner = take_verified_back_target(&mut commit);
    let resume = match commit.resume_back_target_with_retirement(owner, || {}) {
        BackTargetCoreResumeOutcome::Resumed(BackTargetStart::Ready(resume)) => resume,
        BackTargetCoreResumeOutcome::Resumed(BackTargetStart::FailureCleanup(_)) => {
            panic!("an unchanged zero-entering target must not enter failure cleanup")
        }
        BackTargetCoreResumeOutcome::Permanent(_) => {
            panic!("an unchanged zero-entering target must resume")
        }
        BackTargetCoreResumeOutcome::Mismatch { .. } => {
            panic!("the exact zero-entering target receiver must match")
        }
    };
    let after = commit.inner.testing_next_frame_identities();
    assert_eq!(after.0, before.0 + 2);
    assert_eq!(after.1, before.1 + 2);
    let (action, _execution, _continuation) = resume.into_parts();
    assert!(matches!(action, BackTargetResumeAction::Commit(_)));

    let mut pure_truncate = confirmed_back_target_nested_engine();
    settle_nested_history_command(
        &mut pure_truncate,
        HistoryFixtureCommand::Push,
        RouteLocation::new("/items"),
    );
    settle_nested_history_command(
        &mut pure_truncate,
        HistoryFixtureCommand::Push,
        RouteLocation::new("/items/1"),
    );
    let before = pure_truncate.inner.testing_next_frame_identities();
    let owner = take_verified_back_target(&mut pure_truncate);
    let resume = match pure_truncate.resume_back_target_with_retirement(owner, || {}) {
        BackTargetCoreResumeOutcome::Resumed(BackTargetStart::Ready(resume)) => resume,
        BackTargetCoreResumeOutcome::Resumed(BackTargetStart::FailureCleanup(_)) => {
            panic!("pure truncate must not enter failure cleanup")
        }
        BackTargetCoreResumeOutcome::Permanent(_) => {
            panic!("pure truncate of an unchanged target must resume")
        }
        BackTargetCoreResumeOutcome::Mismatch { .. } => {
            panic!("the exact pure-truncate target receiver must match")
        }
    };
    let after = pure_truncate.inner.testing_next_frame_identities();
    assert_eq!(after.0, before.0 + 3);
    assert_eq!(after.1, before.1 + 3);
    let (action, _execution, _continuation) = resume.into_parts();
    assert!(matches!(action, BackTargetResumeAction::Commit(_)));
}

#[test]
fn back_target_nested_resume_uses_real_mount_request() {
    let mut engine = nested_mount_back_fixture();
    let owner = take_verified_back_target(&mut engine);
    let callback_calls = std::cell::Cell::new(0);

    let start = match engine.resume_back_target_with_retirement(owner, || {
        callback_calls.set(callback_calls.get() + 1);
    }) {
        BackTargetCoreResumeOutcome::Resumed(start) => start,
        BackTargetCoreResumeOutcome::Permanent(_) => {
            panic!("an unchanged nested Back target must resume")
        }
        BackTargetCoreResumeOutcome::Mismatch { .. } => {
            panic!("the exact nested Back target receiver must match")
        }
    };

    assert_eq!(callback_calls.get(), 1);
    let BackTargetStart::Ready(resume) = start else {
        panic!("a live nested mount is a normal Ready start")
    };
    let (action, _execution, _continuation) = resume.into_parts();
    assert!(matches!(action, BackTargetResumeAction::MountRequest(_)));
}

#[test]
fn back_target_mount_exhaustion_is_failure_cleanup_not_resume_action() {
    let mut engine = nested_mount_back_fixture();
    let owner = take_verified_back_target(&mut engine);
    engine.inner.testing_exhaust_mount_sequence_counter();
    let ids_before = engine.inner.testing_id_allocator_snapshot();
    let mount_before = engine.inner.testing_mount_issuer_snapshot();
    let callback_calls = std::cell::Cell::new(0);

    let start = match engine.resume_back_target_with_retirement(owner, || {
        callback_calls.set(callback_calls.get() + 1);
    }) {
        BackTargetCoreResumeOutcome::Resumed(start) => start,
        BackTargetCoreResumeOutcome::Permanent(_) => {
            panic!("mount sequence exhaustion belongs to the failure-cleanup branch")
        }
        BackTargetCoreResumeOutcome::Mismatch { .. } => {
            panic!("the exact nested Back target receiver must match")
        }
    };

    assert_eq!(callback_calls.get(), 1);
    let BackTargetStart::FailureCleanup(failure) = start else {
        panic!("mount issue exhaustion must not be represented as a resume action")
    };
    assert_eq!(failure.failure().kind(), NavigationFailureKind::Mount);
    let request = failure.request();
    assert_eq!(engine.inner.testing_id_allocator_snapshot(), ids_before);
    assert_eq!(engine.inner.testing_mount_issuer_snapshot(), mount_before);
    assert!(
        !engine
            .inner
            .testing_history_capability_snapshot()
            .has_owner()
    );
    let record = engine
        .request(request)
        .expect("failure cleanup request remains retained");
    assert_eq!(
        record.status(),
        &RequestStatus::Running(NavigationPhase::CleanupPending)
    );
    assert!(
        record
            .trace()
            .iter()
            .all(|event| { event.kind() != NavigationTraceEventKind::MountRequested })
    );

    let cleanup = engine
        .prepare_failure_cleanup(failure, CleanupManifest::empty())
        .expect("mount issue exhaustion enters the existing cleanup owner chain");
    engine
        .complete_cleanup(cleanup.complete_empty())
        .expect("empty failure cleanup settles through the existing completion");
    assert_eq!(
        engine
            .request(request)
            .expect("recovering request remains retained")
            .status(),
        &RequestStatus::Running(NavigationPhase::Recovering)
    );
    let Some(EngineAction::FrameTask(fallback)) = engine.action() else {
        panic!("a mount issue without a bound error view must recover through fallback")
    };
    assert_eq!(fallback.request(), request);
    assert_eq!(fallback.view(), &RouteViewKey::new("fallback").unwrap());
    assert_eq!(fallback.frame().origin(), &FrameOrigin::RouterFallback);
}

#[test]
fn back_target_mount_issue_exhaustion_recovers_to_nearest_bound_error_after_zero_cleanup() {
    let (mut engine, items_route, items_error_view) = nested_bound_mount_back_fixture();
    let owner = take_verified_back_target(&mut engine);
    engine.inner.testing_exhaust_mount_sequence_counter();
    let ids_before = engine.inner.testing_id_allocator_snapshot();
    let mount_before = engine.inner.testing_mount_issuer_snapshot();
    let active_before = engine.active().clone();
    let history_before = engine.snapshot().history().clone();
    let callback_calls = std::cell::Cell::new(0);

    let start = match engine.resume_back_target_with_retirement(owner, || {
        callback_calls.set(callback_calls.get() + 1);
    }) {
        BackTargetCoreResumeOutcome::Resumed(start) => start,
        BackTargetCoreResumeOutcome::Permanent(_) => {
            panic!("mount issue exhaustion must enter the failure ledger")
        }
        BackTargetCoreResumeOutcome::Mismatch { .. } => {
            panic!("the exact nested Back target receiver must match")
        }
    };
    assert_eq!(callback_calls.get(), 1);
    let BackTargetStart::FailureCleanup(failure) = start else {
        panic!("mount issue exhaustion must first return failure cleanup")
    };
    let request = failure.request();
    assert!(failure.logical_roots().is_empty());
    assert_eq!(failure.failure().kind(), NavigationFailureKind::Mount);
    let ids_after = engine.inner.testing_id_allocator_snapshot();
    assert_eq!(
        ids_after.next_transaction(),
        ids_before.next_transaction() + 1
    );
    assert_eq!(
        ids_after.next_frame_task(),
        ids_before.next_frame_task() + 1
    );
    assert_eq!(ids_after.next_frame(), ids_before.next_frame() + 1);
    assert_eq!(
        ids_after.next_cleanup_batch(),
        ids_before.next_cleanup_batch() + 1
    );
    assert_eq!(
        ids_after.next_mount_sequence(),
        ids_before.next_mount_sequence()
    );
    assert_eq!(engine.inner.testing_mount_issuer_snapshot(), mount_before);
    assert_eq!(engine.active(), &active_before);
    assert_eq!(engine.snapshot().history(), &history_before);
    assert!(engine.action().is_none());

    let cleanup = engine
        .prepare_failure_cleanup(failure, CleanupManifest::empty())
        .expect("zero-residual mount issue must bind the canonical cleanup ledger");
    assert_eq!(cleanup.obligation_count(), 0);
    assert!(engine.action().is_none());
    engine
        .complete_cleanup(cleanup.complete_empty())
        .expect("canonical zero cleanup must settle before recovery publication");

    let Some(EngineAction::FrameTask(recovery)) = engine.action() else {
        panic!("settled Back mount failure must issue the nearest items error view")
    };
    assert_eq!(recovery.request(), request);
    assert_eq!(
        recovery.frame().origin(),
        &FrameOrigin::RouteError(items_route)
    );
    assert_eq!(recovery.inner.identity().branch_index(), 1);
    assert_eq!(recovery.view(), &items_error_view);
    assert_eq!(engine.active(), &active_before);
    assert_eq!(engine.snapshot().history(), &history_before);
    assert_eq!(engine.inner.testing_mount_issuer_snapshot(), mount_before);
    let request_snapshot = engine.request(request).unwrap();
    let trace = request_snapshot.trace();
    let settled = trace
        .iter()
        .position(|event| event.kind() == NavigationTraceEventKind::CleanupSettled)
        .expect("cleanup settlement must be traced");
    let error_issued = trace
        .iter()
        .rposition(|event| {
            event.kind() == NavigationTraceEventKind::FrameTaskIssued
                && event
                    .frame()
                    .is_some_and(|frame| frame.origin() == &FrameOrigin::RouteError(items_route))
        })
        .expect("bound error issue must be traced");
    assert!(settled < error_issued);
}

#[test]
fn back_typed_receivers_keep_branch_specific_owner_signatures() {
    let _: fn(
        &mut RouterEngine,
        VerifiedBackTargetExecutionOwner,
        fn(),
    ) -> BackTargetCoreResumeOutcome = RouterEngine::resume_back_target_with_retirement::<fn()>;
    let _: fn(&mut RouterEngine, BackTargetPermanentOwner) -> BackTargetPermanentSettlementOutcome =
        RouterEngine::settle_back_target_permanent_exact;
    let _: fn(
        &mut RouterEngine,
        VerifiedBackNoTargetCandidate,
        fn(),
    ) -> BackNoTargetSourceRefreezeOutcome =
        RouterEngine::refreeze_back_no_target_source_with_transfer::<fn()>;
    let _: fn(
        &mut RouterEngine,
        BackNoTargetSourceDriftOwner,
        fn(),
    ) -> BackNoTargetSourceDriftSettlementOutcome =
        RouterEngine::settle_back_no_target_source_drift_with_retirement::<fn()>;
    let _: fn(
        &mut RouterEngine,
        VerifiedBackResolutionContradiction,
        fn(),
    ) -> BackContradictionCoreOutcome =
        RouterEngine::fail_back_resolution_contradiction_with_retirement::<fn()>;
}

#[test]
fn host_success_trace_is_ordered_and_uses_canonical_ready_state() {
    let (mut engine, grant) = ready_engine();
    let expected_version = grant.version().clone();
    let expected_slot = grant.top_slot();

    engine.record_top_slot_registered(&grant).unwrap();
    let before_replay = engine.snapshot();
    assert_eq!(
        engine.record_top_slot_registered(&grant),
        Err(IntegrationError::Duplicate)
    );
    assert_eq!(engine.snapshot(), before_replay);
    engine.confirm_host(grant);

    let host = engine.snapshot().host().clone();
    assert_eq!(host.version(), Some(&expected_version));
    assert_eq!(host.top_slot(), Some(expected_slot));
    assert_eq!(
        host.trace()
            .iter()
            .map(crate::HostTraceEvent::kind)
            .collect::<Vec<_>>(),
        vec![
            HostTraceEventKind::AdmissionRequested,
            HostTraceEventKind::HostGranted,
            HostTraceEventKind::TopSlotRegistered,
            HostTraceEventKind::HostReady,
        ]
    );
    assert!(host.trace().iter().all(|event| !matches!(
        event.kind(),
        HostTraceEventKind::SettlementStarted | HostTraceEventKind::SettlementCompleted
    )));
}

#[test]
fn host_rejection_trace_records_only_successful_workflow_transitions() {
    let view = RouteViewKey::new("root").unwrap();
    let fallback = RouteViewKey::new("fallback").unwrap();
    let mut engine = RouterEngine::install(tree(&view), fallback).unwrap();

    let token = engine.request_host_admission().unwrap();
    engine.reject_host_admission(token).unwrap();
    let token = engine.request_host_admission().unwrap();
    let grant = engine.grant_host_admission(&token).unwrap();
    engine.reject_host_after_mutation(grant).unwrap();

    let host = engine.snapshot().host().clone();
    assert!(host.version().is_none());
    assert!(host.top_slot().is_none());
    assert_eq!(
        host.trace()
            .iter()
            .map(crate::HostTraceEvent::kind)
            .collect::<Vec<_>>(),
        vec![
            HostTraceEventKind::AdmissionRequested,
            HostTraceEventKind::AdmissionRejected,
            HostTraceEventKind::AdmissionRequested,
            HostTraceEventKind::HostGranted,
            HostTraceEventKind::AdmissionRejectedAfterMutation,
        ]
    );
}

#[test]
fn request_lookup_bridge_preserves_found_not_retained_and_unknown() {
    let mut engine = confirmed_engine();
    let requests = (0..66)
        .map(|_| settle_push(&mut engine, RouteLocation::new("/")))
        .collect::<Vec<_>>();

    assert!(matches!(
        engine.request_lookup(requests[0]),
        RequestLookup::NotRetained
    ));
    assert!(matches!(
        engine.request_lookup(requests[2]),
        RequestLookup::Found(_)
    ));

    let mut foreign = confirmed_engine();
    let unknown = foreign.push(RouteLocation::new("/")).unwrap();
    assert!(matches!(
        engine.request_lookup(unknown),
        RequestLookup::Unknown
    ));
}

#[test]
fn frozen_request_retention_classifier_rejects_foreign_and_future_ids() {
    let mut engine = confirmed_engine();
    let requests = (0..66)
        .map(|_| settle_push(&mut engine, RouteLocation::new("/")))
        .collect::<Vec<_>>();
    let snapshot = engine.snapshot();

    assert_eq!(
        snapshot.request_retention().classify(requests[0]),
        MissingRequestClassification::NotRetained
    );

    let mut foreign = confirmed_engine();
    let foreign_request = foreign.push(RouteLocation::new("/")).unwrap();
    assert_eq!(
        snapshot.request_retention().classify(foreign_request),
        MissingRequestClassification::Unknown
    );

    let future_request = engine.push(RouteLocation::new("/")).unwrap();
    assert_eq!(
        snapshot.request_retention().classify(future_request),
        MissingRequestClassification::Unknown
    );
}

#[test]
fn router_projection_uses_only_current_request_then_clears_at_terminal() {
    let mut engine = confirmed_engine();
    let request = engine.push(RouteLocation::new("/")).unwrap();
    engine.collect();

    let running = engine.snapshot();
    assert_eq!(running.requested(), Some(&RouteLocation::new("/")));
    assert!(running.matched().is_some());
    assert_eq!(running.active().kind(), ActivePresentationKind::None);
    assert_eq!(running.availability(), &RouterAvailability::Ready);
    assert_eq!(
        running.pending_phase(),
        Some(&NavigationPhase::ApplyingFrame(0))
    );
    assert_eq!(running.running_request(), Some(request));
    assert_eq!(running.history().len(), 0);
    assert_eq!(running.earliest_retained_sequence(), None);
    assert!(running.diagnostics().events().is_empty());
    assert!(running.host().version().is_some());

    let EngineAction::FrameTask(task) = engine.action().unwrap() else {
        panic!("first push must issue a frame task")
    };
    let ticket = engine.report_applied(task).unwrap();
    let prepared = engine
        .prepare_commit(&ticket, CleanupManifest::empty())
        .unwrap();
    let cleanup = prepared.cleanup().clone();
    let validated = engine.validate_publication(prepared).unwrap();
    validated.publish(|| {});
    engine.complete_cleanup(cleanup.complete_empty()).unwrap();

    let terminal = engine.snapshot();
    assert!(terminal.requested().is_none());
    assert!(terminal.matched().is_none());
    assert!(terminal.pending_phase().is_none());
    assert!(terminal.running_request().is_none());
    assert_eq!(terminal.active().kind(), ActivePresentationKind::Route);
    assert_eq!(terminal.history().current(), Some(&RouteLocation::new("/")));
    assert_eq!(
        terminal.earliest_retained_sequence(),
        Some(request.sequence())
    );
}

#[test]
fn cleanup_receipt_observation_precedes_aggregate_and_stale_is_zero_write() {
    let mut engine = confirmed_engine();
    settle_push(&mut engine, RouteLocation::new("/"));
    let leaving = engine.active().frames()[0].clone();

    let request = engine
        .push(RouteLocation::new("/").with_fragment("details"))
        .unwrap();
    engine.collect();
    let EngineAction::FrameTask(task) = engine.action().unwrap() else {
        panic!("fragment push must issue a frame task")
    };
    let ticket = engine.report_applied(task).unwrap();
    let prepared = engine
        .prepare_commit(&ticket, CleanupManifest::new(vec![leaving], 41, 1))
        .unwrap();
    let cleanup = prepared.cleanup().clone();
    let stale = cleanup.clone();
    let validated = engine.validate_publication(prepared).unwrap();
    validated.publish(|| {});

    engine
        .observe_cleanup_receipt(&cleanup, CleanupDisposition::Removed)
        .unwrap();
    let receipt_trace = engine.request(request).unwrap().trace().to_vec();
    assert_eq!(
        receipt_trace.last().map(NavigationTraceEvent::kind),
        Some(NavigationTraceEventKind::CleanupSettled)
    );
    assert_eq!(
        receipt_trace.last().unwrap().cleanup_disposition(),
        Some(CleanupDisposition::Removed)
    );
    assert_eq!(
        engine.request(request).unwrap().status(),
        &RequestStatus::Running(NavigationPhase::PostCommitCleanup)
    );

    engine.complete_cleanup(cleanup.complete(43, 1)).unwrap();
    let trace = engine.request(request).unwrap().trace().to_vec();
    let cleanup_events = trace
        .iter()
        .filter(|event| event.kind() == NavigationTraceEventKind::CleanupSettled)
        .map(NavigationTraceEvent::cleanup_disposition)
        .collect::<Vec<_>>();
    assert_eq!(
        cleanup_events,
        vec![Some(CleanupDisposition::Removed), None]
    );
    assert_eq!(
        trace.last().map(NavigationTraceEvent::kind),
        Some(NavigationTraceEventKind::RequestTerminal)
    );

    let before_snapshot = engine.snapshot();
    let before_trace = trace;
    assert_eq!(
        engine.observe_cleanup_receipt(&stale, CleanupDisposition::AlreadyAbsent),
        Err(IntegrationError::Stale)
    );
    assert_eq!(engine.snapshot(), before_snapshot);
    assert_eq!(engine.request(request).unwrap().trace(), before_trace);
}

#[test]
fn cleanup_summary_projection_accepts_only_read_only_ledger_facts() {
    let summary = project_cleanup_summary(
        true,
        3,
        Some(CleanupDisposition::QuarantinedForeignDescendant),
    );

    assert!(summary.foreground_pending());
    assert_eq!(summary.quarantine_count(), 3);
    assert_eq!(
        summary.last_disposition(),
        Some(CleanupDisposition::QuarantinedForeignDescendant)
    );
}

#[test]
fn sealed_integration_projects_host_and_root_task_without_raw_authority_mutation() {
    let (mut engine, grant) = ready_engine();
    let expected_host = grant.version().clone();
    let expected_slot = grant.top_slot();

    engine.confirm_host(grant);
    let request = engine.push(RouteLocation::new("/")).unwrap();
    engine.collect();
    let EngineAction::FrameTask(mut task) = engine.action().unwrap() else {
        panic!("first root push should produce one frame task")
    };

    assert_eq!(task.request(), request);
    assert_eq!(task.frame().host(), expected_host.host());
    assert_eq!(task.frame().slot(), expected_slot);
    assert_eq!(task.view(), &RouteViewKey::new("root").unwrap());
    assert_eq!(task.take_input().location(), &RouteLocation::new("/"));
    assert_eq!(
        engine.request(request).unwrap().status(),
        &RequestStatus::Running(NavigationPhase::ApplyingFrame(0))
    );
}

#[test]
fn prepared_publication_runs_the_ecs_mutation_before_infallible_core_publish() {
    let (mut engine, grant) = ready_engine();
    engine.confirm_host(grant);
    let request = engine.push(RouteLocation::new("/")).unwrap();
    engine.collect();
    let EngineAction::FrameTask(task) = engine.action().unwrap() else {
        panic!("first root push should produce one frame task")
    };
    let ticket = engine.report_applied(task).unwrap();
    let prepared = engine
        .prepare_commit(&ticket, CleanupManifest::empty())
        .unwrap();
    let cleanup = prepared.cleanup().clone();
    let replay = cleanup.clone().complete_empty();
    let malformed = cleanup.clone().complete(7, 0);
    let mut mutation_ran = false;

    let validated = engine.validate_publication(prepared).unwrap();
    validated.publish(|| mutation_ran = true);

    assert!(mutation_ran);
    assert_eq!(engine.active().location(), Some(&RouteLocation::new("/")));
    assert_eq!(engine.history().len(), 1);
    assert_eq!(engine.history().current(), Some(&RouteLocation::new("/")));
    assert_eq!(
        engine.request(request).unwrap().status(),
        &RequestStatus::Running(NavigationPhase::PostCommitCleanup)
    );

    engine.complete_cleanup(cleanup.complete_empty()).unwrap();
    assert_eq!(
        engine.complete_cleanup(replay),
        Err(IntegrationError::Duplicate)
    );
    assert_eq!(
        engine.complete_cleanup(malformed),
        Err(IntegrationError::Invalid)
    );
    assert_eq!(
        engine.request(request).unwrap().status(),
        &RequestStatus::Succeeded
    );
}

#[test]
fn prepared_replace_ticket_cannot_revive_fail_closed_integration_state() {
    let (mut engine, grant) = ready_engine();
    engine.record_top_slot_registered(&grant).unwrap();
    let lease = engine.confirm_host(grant);
    settle_push(&mut engine, RouteLocation::new("/"));
    let leaving = engine.active().frames()[0].clone();
    let request = engine
        .replace(RouteLocation::new("/").with_fragment("details"))
        .unwrap();
    engine.collect();
    let EngineAction::FrameTask(task) = engine.action().unwrap() else {
        panic!("fragment replace issues the real replacement task")
    };
    let ticket = engine.report_applied(task).unwrap();
    let prepared = engine
        .prepare_commit(
            &ticket,
            CleanupManifest::new(vec![leaving], 0x5354_414c_45, 1),
        )
        .expect("replace prepares before authority loss");

    match engine.fail_closed_authority_protocol_retaining(Some(lease), || {}) {
        Ok(()) => {}
        Err(_) => panic!("the live lease must enter the real fail-closed terminal"),
    }
    let terminal_snapshot = engine.snapshot();
    let terminal_status = engine.request(request).unwrap().status().clone();
    let terminal_trace = engine.request(request).unwrap().trace().to_vec();
    let terminal_owner = engine.inner.testing_history_capability_snapshot();
    assert!(!terminal_owner.has_owner());

    let mutation_ran = std::cell::Cell::new(false);
    assert!(matches!(
        engine.validate_publication(prepared),
        Err(IntegrationError::Stale)
    ));

    assert_eq!(
        (
            mutation_ran.get(),
            engine.snapshot(),
            engine.request(request).unwrap().status().clone(),
            engine.request(request).unwrap().trace().to_vec(),
            engine.inner.testing_history_capability_snapshot(),
        ),
        (
            false,
            terminal_snapshot,
            terminal_status,
            terminal_trace,
            terminal_owner,
        ),
        "the integration ticket is non-authorizing after terminal and cannot restore host/state/current/history"
    );
}

#[test]
fn sealed_install_binding_is_used_for_engine_issued_router_fallback() {
    let (mut engine, grant) = ready_engine();
    engine.confirm_host(grant);
    let request = engine.push(RouteLocation::new("/")).unwrap();
    engine.collect();
    let EngineAction::FrameTask(normal) = engine.action().unwrap() else {
        panic!("normal root task expected")
    };

    let failure = engine
        .report_failed(normal, ViewFailureKind::Build, "normal build failed")
        .unwrap()
        .expect("zero-residual root failure must enter cleanup");
    assert!(failure.logical_roots().is_empty());
    assert!(engine.action().is_none());
    let cleanup = engine
        .prepare_failure_cleanup(failure, CleanupManifest::empty())
        .unwrap();
    engine.complete_cleanup(cleanup.complete_empty()).unwrap();

    let EngineAction::FrameTask(fallback) = engine.action().unwrap() else {
        panic!("router fallback task expected")
    };
    assert_eq!(fallback.request(), request);
    assert_eq!(fallback.view(), &RouteViewKey::new("fallback").unwrap());
    assert_eq!(fallback.frame().origin(), &FrameOrigin::RouterFallback);
    assert_eq!(
        fallback.input().failure().map(NavigationFailure::kind),
        Some(NavigationFailureKind::Build)
    );
}

#[test]
fn physical_root_residual_requires_sealed_cleanup_before_fallback() {
    let (mut engine, grant) = ready_engine();
    engine.confirm_host(grant);
    let request = engine.push(RouteLocation::new("/")).unwrap();
    engine.collect();
    let EngineAction::FrameTask(normal) = engine.action().unwrap() else {
        panic!("normal root task expected")
    };

    let failure = engine
        .report_failed_with_physical_residual(
            normal,
            ViewFailureKind::Apply,
            "partial root apply failed",
        )
        .unwrap();
    assert!(failure.logical_roots().is_empty());
    assert!(engine.action().is_none());
    let cleanup = engine
        .prepare_failure_cleanup(failure, CleanupManifest::new(Vec::new(), 0x51_45_41_4c, 2))
        .unwrap();
    assert_eq!(cleanup.obligation_count(), 2);
    assert!(engine.action().is_none());
    assert_eq!(
        engine.request(request).unwrap().status(),
        &RequestStatus::Running(NavigationPhase::CleanupPending)
    );

    engine
        .complete_cleanup(cleanup.complete(0x43_4f_4d_50, 2))
        .unwrap();

    assert_eq!(
        engine.request(request).unwrap().status(),
        &RequestStatus::Running(NavigationPhase::Recovering)
    );
    assert!(matches!(engine.action(), Some(EngineAction::FrameTask(_))));
}

#[test]
fn rejected_manifest_does_not_consume_the_single_commit_ticket() {
    let (mut engine, grant) = ready_engine();
    engine.confirm_host(grant);
    engine.push(RouteLocation::new("/")).unwrap();
    engine.collect();
    let EngineAction::FrameTask(task) = engine.action().unwrap() else {
        panic!("first root push should produce one frame task")
    };
    let non_cleanup_root = task.frame().clone();
    let ticket = engine.report_applied(task).unwrap();

    let rejected =
        engine.prepare_commit(&ticket, CleanupManifest::new(vec![non_cleanup_root], 17, 1));
    assert!(matches!(rejected, Err(IntegrationError::InvalidManifest)));

    let prepared = engine
        .prepare_commit(&ticket, CleanupManifest::empty())
        .unwrap();
    let validated = engine.validate_publication(prepared).unwrap();
    validated.publish(|| {});
    assert_eq!(engine.history().len(), 1);
}

#[test]
fn two_prepared_candidates_can_cancel_one_and_publish_the_other() {
    let mut engine = confirmed_engine();
    let original = RouteLocation::new("/");
    settle_push(&mut engine, original.clone());
    let history = engine.snapshot().history().clone();
    let active = engine.active().frames().to_vec();

    let replacement = RouteLocation::new("/").with_search("value=preview");
    let request = engine.replace(replacement).unwrap();
    engine.collect();
    let Some(EngineAction::FrameTask(task)) = engine.action() else {
        panic!("candidate must allocate a distinct frame");
    };
    let candidate = task.frame().clone();
    let ticket = engine.report_applied(task).unwrap();
    let Ok(discard) = engine.park_ready_navigation(ticket) else {
        panic!("the first request is ready to park");
    };
    assert_eq!(
        engine.request(discard).unwrap().status(),
        &RequestStatus::Running(NavigationPhase::PreviewReady)
    );

    let target = RouteLocation::new("/").with_search("value=selected");
    let winner = engine.push(target.clone()).unwrap();
    engine.collect();
    let Some(EngineAction::FrameTask(task)) = engine.action() else {
        panic!("the second candidate uses the available staging lane");
    };
    let winner_frame = task.frame().clone();
    let ticket = engine.report_applied(task).unwrap();
    let Ok(publish) = engine.park_ready_navigation(ticket) else {
        panic!("the second request is ready to park");
    };

    let Ok(cleanup) = engine.discard_parked_navigation(discard) else {
        panic!("the unpublished request should cancel");
    };
    assert_eq!(cleanup.logical_roots(), std::slice::from_ref(&candidate));
    let cleanup = engine
        .prepare_failure_cleanup(cleanup, CleanupManifest::new(vec![candidate], 181, 1))
        .unwrap();
    engine.complete_cleanup(cleanup.complete(191, 1)).unwrap();

    assert!(matches!(
        engine.request(request).unwrap().status(),
        RequestStatus::Failed(error) if error.kind() == NavigationFailureKind::Cancelled
    ));
    assert_eq!(engine.snapshot().history(), &history);
    assert_eq!(engine.active().frames(), active);
    assert_eq!(engine.active().location(), Some(&original));
    assert!(engine.action().is_none());

    let Ok(ticket) = engine.resume_parked_navigation(publish) else {
        panic!("cancelling the first candidate preserved the source of the second");
    };
    assert_eq!(ticket.request(), winner);
    let prepared = engine
        .prepare_commit(&ticket, CleanupManifest::new(active, 199, 1))
        .unwrap();
    let cleanup = prepared.cleanup().clone();
    engine
        .validate_publication(prepared)
        .unwrap()
        .publish(|| {});
    engine.complete_cleanup(cleanup.complete(203, 1)).unwrap();
    assert_eq!(engine.active().location(), Some(&target));
    assert_eq!(engine.active().frames(), &[winner_frame]);
    assert_eq!(engine.history().len(), 2);
}

#[test]
fn source_change_rejects_parked_publication_but_allows_candidate_cleanup() {
    let mut engine = confirmed_engine();
    settle_push(&mut engine, RouteLocation::new("/"));

    let candidate = RouteLocation::new("/").with_search("value=candidate");
    let request = engine.push(candidate).unwrap();
    engine.collect();
    let Some(EngineAction::FrameTask(task)) = engine.action() else {
        panic!("candidate frame expected");
    };
    let frame = task.frame().clone();
    let ticket = engine.report_applied(task).unwrap();
    assert!(matches!(engine.park_ready_navigation(ticket), Ok(id) if id == request));

    let externally_selected = RouteLocation::new("/").with_search("value=actual");
    settle_changed_history_push(&mut engine, externally_selected.clone());
    let history = engine.snapshot().history().clone();
    assert!(matches!(
        engine.resume_parked_navigation(request),
        Err(IntegrationError::Stale)
    ));

    let cleanup = engine.discard_parked_navigation(request).unwrap();
    assert_eq!(cleanup.logical_roots(), std::slice::from_ref(&frame));
    let cleanup = engine
        .prepare_failure_cleanup(cleanup, CleanupManifest::new(vec![frame], 181, 1))
        .unwrap();
    engine.complete_cleanup(cleanup.complete(191, 1)).unwrap();
    assert_eq!(engine.snapshot().history(), &history);
    assert_eq!(engine.active().location(), Some(&externally_selected));
}

#[test]
fn queued_push_has_no_lifecycle_action_until_collect() {
    let (mut engine, grant) = ready_engine();
    engine.confirm_host(grant);

    engine.push(RouteLocation::new("/")).unwrap();
    assert!(engine.action().is_none());

    engine.collect();
    assert!(matches!(engine.action(), Some(EngineAction::FrameTask(_))));
}
