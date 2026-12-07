use super::*;

/// The ready navigation's original owners while the staging lane prepares
/// another candidate. Restoring them requires the same published source.
pub(crate) struct ParkedNavigation {
    source: PreviewSource,
    work: CurrentWork,
    history_effect: HistoryCommitCapability,
    ticket: CommitTicket,
}

#[derive(Eq, PartialEq)]
struct PreviewSource {
    host: HostVersion,
    active: Vec<RouteFrameVersion>,
    history_incarnation: HistoryIncarnation,
    history_revision: HistoryRevision,
}

impl ParkedNavigation {
    fn request(&self) -> NavigationRequestId {
        self.ticket.identity().request()
    }
}

impl RouterEngine {
    pub(crate) fn enqueue_preview(
        &mut self,
        location: RouteLocation,
    ) -> Result<NavigationRequestId, PushError> {
        let request = self.enqueue_push(location)?;
        self.record_mut(request)
            .expect("enqueue retains requested navigation")
            .preview = true;
        Ok(request)
    }

    pub(crate) fn cancel_queued_preview(&mut self, request: NavigationRequestId) -> bool {
        let Some(index) = self
            .queue
            .iter()
            .position(|queued| queued.request == request)
        else {
            return false;
        };
        if !self
            .record_mut(request)
            .is_some_and(|record| record.preview)
        {
            return false;
        }
        self.queue.remove(index);
        self.finish_cancelled_preview(request);
        true
    }

    fn finish_cancelled_preview(&mut self, request: NavigationRequestId) {
        let record = self.record_mut(request).expect("preview owns its request");
        record
            .transition(RequestStatus::Failed(NavigationFailure::new(
                NavigationFailureKind::Cancelled,
                "navigation cancelled",
            )))
            .expect("preview is not terminal");
        record
            .append_trace(NavigationTraceEvent::request_terminal())
            .expect("preview trace is open");
        self.retain_terminal_records();
    }

    pub(crate) fn can_release_parked_preview(&self, request: NavigationRequestId) -> bool {
        self.parked_preview_index(request).is_ok_and(|index| {
            self.preview_source().as_ref() == Some(&self.parked_previews[index].source)
        })
    }

    /// Settle a parked preview whose isolated physical branch has been released.
    pub(crate) fn finish_released_preview(&mut self, request: NavigationRequestId) -> bool {
        let Ok(index) = self.parked_preview_index(request) else {
            return false;
        };
        self.parked_previews.remove(index);
        self.finish_cancelled_preview(request);
        true
    }

    fn preview_source(&self) -> Option<PreviewSource> {
        if self.state.availability() != &RouterAvailability::Ready {
            return None;
        }
        Some(PreviewSource {
            host: self.state.host()?.clone(),
            active: self.state.active().frames().to_vec(),
            history_incarnation: self.history.incarnation(),
            history_revision: self.history.revision(),
        })
    }

    fn ready_preview_work(&self, ticket: &CommitTicket) -> Result<(), CommitError> {
        self.inspect_commit_identity(ticket)?;
        if self.action.is_some()
            || self.prepared_publication_authority.is_some()
            || self.pending_retained_transfer.is_some()
            || self.pending_history_preparation_error.is_some()
            || !matches!(
                self.current.as_ref().map(|work| &work.attempt),
                Some(AttemptKind::Normal(
                    NavigationKind::Push | NavigationKind::Replace
                ))
            )
        {
            return Err(CommitError::Stale);
        }
        Ok(())
    }

    fn preview_lane_is_idle(&self) -> bool {
        self.current.is_none()
            && self.action.is_none()
            && self.current_history_capability.is_none()
            && self.pending_history_preparation_error.is_none()
            && self.prepared_publication_authority.is_none()
            && self.pending_no_target_back.is_none()
            && self.pending_back_no_target_authority.is_none()
            && self.pending_back_target_permanent_cleanup.is_none()
            && self.pending_retained_miss_cleanup.is_none()
            && self.pending_retained_transfer.is_none()
            && self.pending_idle_host_loss.is_none()
            && self.state.current_request().is_none()
    }

    pub(crate) fn park_ready_navigation(
        &mut self,
        ticket: CommitTicket,
    ) -> Result<NavigationRequestId, (CommitTicket, CommitError)> {
        if let Err(error) = self.ready_preview_work(&ticket) {
            return Err((ticket, error));
        }
        let Some(source) = self.preview_source() else {
            return Err((ticket, CommitError::Stale));
        };
        let Some(history_effect) = self.current_history_capability.take() else {
            return Err((ticket, CommitError::Stale));
        };
        let work = self.current.take().expect("ready preview owns its work");
        let request = ticket.identity().request();
        self.transition_with_trace(request, NavigationPhase::PreviewReady);
        self.state.set_request(None);
        self.parked_previews.push(ParkedNavigation {
            source,
            work,
            history_effect,
            ticket,
        });
        Ok(request)
    }

    pub(crate) fn resume_parked_navigation(
        &mut self,
        request: NavigationRequestId,
    ) -> Result<CommitTicket, CommitError> {
        let index = self.parked_preview_index(request)?;
        let parked = &self.parked_previews[index];
        if self.preview_source().as_ref() != Some(&parked.source)
            || parked
                .work
                .reconciliation
                .as_ref()
                .is_some_and(|projection| {
                    projection.retained().iter().any(|selected| {
                        !self
                            .retained_leaves
                            .iter()
                            .any(|entry| entry.is_live() && entry.projection() == selected)
                    })
                })
        {
            return Err(CommitError::Stale);
        }

        let ParkedNavigation {
            work,
            history_effect,
            ticket,
            ..
        } = self.parked_previews.remove(index);
        self.current = Some(work);
        self.current_history_capability = Some(history_effect);
        self.record_mut(request)
            .expect("parked request is retained")
            .preview = false;
        self.transition_with_trace(request, NavigationPhase::ReadyToSwitch);
        Ok(ticket)
    }

    /// Publication needs a current source. Cleanup owns the discarded work
    /// itself, so it can still settle after a different source was published.
    pub(crate) fn discard_parked_navigation(
        &mut self,
        request: NavigationRequestId,
    ) -> Result<FailureCleanupRequest, CommitError> {
        let index = self.parked_preview_index(request)?;
        self.current = Some(self.parked_previews.remove(index).work);
        Ok(self.begin_preview_cleanup())
    }

    fn parked_preview_index(&self, request: NavigationRequestId) -> Result<usize, CommitError> {
        if !self.preview_lane_is_idle() {
            return Err(CommitError::Stale);
        }
        self.parked_previews
            .iter()
            .position(|parked| parked.request() == request)
            .ok_or(CommitError::Stale)
    }

    pub(super) fn retained_used_by_preview(&self, frame: &RouteFrameVersion) -> bool {
        self.parked_previews
            .iter()
            .any(|parked| parked.work.selected_retained_frames.contains(frame))
    }

    fn begin_preview_cleanup(&mut self) -> FailureCleanupRequest {
        self.begin_failure_cleanup_with_continuation(
            PendingFailureKind::Cancelled,
            NavigationFailure::new(NavigationFailureKind::Cancelled, "navigation cancelled"),
            FailureCleanupContinuationOwner::Terminal,
        )
    }
}
