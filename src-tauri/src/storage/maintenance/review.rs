use crate::{
    agents::{AgentKind, SessionId},
    projects::EnvironmentId,
};
use serde::Deserialize;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const REVIEW_LIFETIME: Duration = Duration::from_secs(180);

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(crate) enum Action {
    CompactStore,
    RemoveGuest {
        sandbox: String,
        reference: Option<String>,
    },
    RemoveInstallations {
        project_id: String,
        environment_id: EnvironmentId,
        agent: AgentKind,
    },
}

enum State<T> {
    Idle,
    Preparing(SessionId),
    Ready {
        request: SessionId,
        token: SessionId,
        expires: Instant,
        reviewed: T,
    },
    Applying,
}

pub(super) struct Reviews<T>(Arc<Mutex<State<T>>>);

impl<T> Default for Reviews<T> {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(State::Idle)))
    }
}

impl<T> Clone for Reviews<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> Reviews<T> {
    pub(super) fn prepare(&self, request: SessionId) -> Result<(), String> {
        let mut state = self.0.lock().map_err(|error| error.to_string())?;
        if matches!(*state, State::Applying) {
            return Err("Storage maintenance is already in progress.".into());
        }
        *state = State::Preparing(request);
        Ok(())
    }

    pub(super) fn publish(&self, request: SessionId, reviewed: T) -> Result<SessionId, String> {
        let mut state = self.0.lock().map_err(|error| error.to_string())?;
        if !matches!(&*state, State::Preparing(current) if *current == request) {
            return Err("This storage review was canceled or replaced.".into());
        }
        let token = SessionId::generate()?;
        *state = State::Ready {
            request,
            token: token.clone(),
            expires: Instant::now() + REVIEW_LIFETIME,
            reviewed,
        };
        Ok(token)
    }

    pub(super) fn cancel(&self, request: &SessionId) -> Result<(), String> {
        let mut state = self.0.lock().map_err(|error| error.to_string())?;
        if matches!(&*state, State::Preparing(current) | State::Ready { request: current, .. } if current == request)
        {
            *state = State::Idle;
        }
        Ok(())
    }

    pub(super) fn apply(&self, token: &SessionId) -> Result<(T, Applying<T>), String> {
        let mut state = self.0.lock().map_err(|error| error.to_string())?;
        if !matches!(&*state, State::Ready { token: current, expires, .. } if current == token && *expires > Instant::now())
        {
            return Err(
                "This storage review expired or was already used. Review the action again.".into(),
            );
        }
        let State::Ready { reviewed, .. } = std::mem::replace(&mut *state, State::Applying) else {
            unreachable!("Ready was checked under the review lock")
        };
        Ok((reviewed, Applying(self.clone())))
    }
}

pub(super) struct Applying<T>(Reviews<T>);

impl<T> Drop for Applying<T> {
    fn drop(&mut self) {
        *self.0 .0.lock().unwrap_or_else(|error| error.into_inner()) = State::Idle;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canceled_and_replaced_previews_cannot_publish_or_consume_a_new_review() {
        let reviews = Reviews::default();
        let old = SessionId::generate().unwrap();
        let current = SessionId::generate().unwrap();
        reviews.prepare(old.clone()).unwrap();
        reviews.prepare(current.clone()).unwrap();
        assert!(reviews.publish(old.clone(), 1).is_err());
        let token = reviews.publish(current.clone(), 2).unwrap();
        reviews.cancel(&old).unwrap();
        reviews.cancel(&current).unwrap();
        assert!(reviews.apply(&token).is_err());
        assert!(reviews.publish(current, 2).is_err());
    }

    #[test]
    fn simultaneous_applies_have_one_owner_and_never_reuse_a_token() {
        let reviews = Reviews::default();
        let request = SessionId::generate().unwrap();
        reviews.prepare(request.clone()).unwrap();
        let token = reviews.publish(request.clone(), "reviewed").unwrap();
        let (value, apply) = reviews.apply(&token).unwrap();
        assert_eq!(value, "reviewed");
        assert!(reviews.apply(&token).is_err());
        assert!(reviews.prepare(request.clone()).is_err());
        reviews.cancel(&request).unwrap();
        assert!(reviews.prepare(request.clone()).is_err());
        drop(apply);
        reviews.prepare(request).unwrap();
        assert!(reviews.apply(&token).is_err());
    }
}
