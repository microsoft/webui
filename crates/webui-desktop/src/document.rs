// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use crate::ipc::{DocumentActivation, IpcErrorCode};

// Shared epoch policy only. Platform owners retain native navigation IDs,
// proof/session storage, timers and FFI objects, and retire them before advancing.
#[derive(Clone, Copy, Default)]
pub(crate) struct DocumentEpoch {
    pub(crate) navigation: u64,
    pub(crate) committed: bool,
    pub(crate) closed: bool,
    pub(crate) unavailable_code: Option<IpcErrorCode>,
}

impl DocumentEpoch {
    pub(crate) fn advance(&mut self) -> Option<u64> {
        if self.closed {
            return None;
        }
        let had_document = self.navigation > 0;
        let Some(next) = self.navigation.checked_add(1) else {
            self.close();
            return None;
        };
        self.navigation = next;
        self.committed = false;
        self.unavailable_code = had_document.then_some(IpcErrorCode::Navigated);
        Some(next)
    }

    pub(crate) fn commit(&mut self) -> Option<u64> {
        if self.closed || self.committed || self.navigation == 0 {
            return None;
        }
        self.committed = true;
        self.unavailable_code = None;
        Some(self.navigation)
    }

    pub(crate) fn retire(&mut self, code: IpcErrorCode) {
        if !self.closed {
            self.committed = false;
            self.unavailable_code = Some(code);
        }
    }

    pub(crate) fn close(&mut self) {
        self.closed = true;
        self.committed = false;
        self.unavailable_code = Some(IpcErrorCode::Closed);
    }

    pub(crate) fn current(&self, navigation: u64) -> bool {
        !self.closed && self.committed && self.navigation == navigation
    }

    pub(crate) fn request_error(&self, has_session: bool) -> Option<IpcErrorCode> {
        if self.closed {
            Some(IpcErrorCode::Closed)
        } else if self.committed && has_session {
            None
        } else {
            Some(self.unavailable_code.unwrap_or(IpcErrorCode::NotReady))
        }
    }

    pub(crate) fn accepts(
        &self,
        pending: Option<&DocumentActivation>,
        received: &DocumentActivation,
    ) -> bool {
        self.current(received.navigation)
            && pending.is_some_and(|pending| proof_matches(pending, received))
    }
}

pub(crate) fn proof_matches(pending: &DocumentActivation, received: &DocumentActivation) -> bool {
    let difference = pending
        .document_nonce
        .iter()
        .chain(&pending.challenge)
        .zip(received.document_nonce.iter().chain(&received.challenge))
        .fold(0_u8, |difference, (a, b)| difference | (a ^ b));
    pending.navigation == received.navigation && difference == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_epochs_cannot_commit_twice_revive_or_wrap() {
        let mut epoch = DocumentEpoch::default();
        assert_eq!(epoch.commit(), None);
        assert_eq!(epoch.advance(), Some(1));
        assert!(!epoch.current(1));
        assert_eq!(epoch.commit(), Some(1));
        assert_eq!(epoch.commit(), None);
        assert!(epoch.current(1));
        assert_eq!(epoch.advance(), Some(2));
        assert!(!epoch.current(1));
        epoch.navigation = u64::MAX;
        assert_eq!(epoch.advance(), None);
        assert!(epoch.closed);
        assert_eq!(epoch.commit(), None);
        assert_eq!(epoch.advance(), None);
    }

    #[test]
    fn document_epoch_preserves_native_retirement_codes_across_transitions() {
        let mut epoch = DocumentEpoch::default();
        assert_eq!(epoch.request_error(false), Some(IpcErrorCode::NotReady));
        assert_eq!(epoch.advance(), Some(1));
        assert_eq!(epoch.request_error(false), Some(IpcErrorCode::NotReady));
        assert_eq!(epoch.commit(), Some(1));
        assert_eq!(epoch.request_error(false), Some(IpcErrorCode::NotReady));
        assert_eq!(epoch.request_error(true), None);

        // Navigating away from a document preserves Navigated until the next commit.
        assert_eq!(epoch.advance(), Some(2));
        assert_eq!(epoch.request_error(false), Some(IpcErrorCode::Navigated));
        assert_eq!(epoch.request_error(true), Some(IpcErrorCode::Navigated));
        assert_eq!(epoch.commit(), Some(2));
        assert_eq!(epoch.request_error(false), Some(IpcErrorCode::NotReady));
        assert_eq!(epoch.request_error(true), None);

        // Explicit disconnect / transport retirement preserves its reason.
        for code in [IpcErrorCode::Closed, IpcErrorCode::Transport] {
            epoch.retire(code);
            assert!(!epoch.current(2));
            assert_eq!(epoch.request_error(false), Some(code));
            assert_eq!(epoch.request_error(true), Some(code));
        }

        // Terminal close always reports Closed and cannot be overwritten.
        epoch.close();
        epoch.retire(IpcErrorCode::Transport);
        assert_eq!(epoch.advance(), None);
        assert_eq!(epoch.commit(), None);
        assert_eq!(epoch.request_error(false), Some(IpcErrorCode::Closed));
        assert_eq!(epoch.request_error(true), Some(IpcErrorCode::Closed));
    }
}
