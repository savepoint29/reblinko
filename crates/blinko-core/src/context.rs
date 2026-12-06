use uuid::Uuid;

/// Authenticated actor information carried with an application request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActorContext {
    pub account_id: i64,
    pub role: String,
}

/// Runtime-independent request metadata.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RequestContext {
    pub request_id: Uuid,
    pub actor: Option<ActorContext>,
}

impl RequestContext {
    #[must_use]
    pub fn anonymous(request_id: Uuid) -> Self {
        Self {
            request_id,
            actor: None,
        }
    }

    #[must_use]
    pub fn authenticated(request_id: Uuid, account_id: i64, role: impl Into<String>) -> Self {
        Self {
            request_id,
            actor: Some(ActorContext {
                account_id,
                role: role.into(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authenticated_context_keeps_actor_and_request_id() {
        let request_id = Uuid::new_v4();
        let context = RequestContext::authenticated(request_id, 42, "user");

        assert_eq!(context.request_id, request_id);
        assert_eq!(
            context.actor.as_ref().map(|actor| actor.account_id),
            Some(42)
        );
    }
}
