//! Verification and reset emails through the `ForkLaunch` managed email gateway
//! (contract section 9.9). `iam-base` holds no mail credential.
use forklaunch_core::http::email_client::{EmailAddresses, EmailClient, EmailSendRequest};
use std::collections::BTreeMap;

pub enum Kind {
    Verification,
    Reset,
}

/// Sends one message; `Err` when the gateway refuses it.
pub async fn send(client: &EmailClient, to: &str, kind: &Kind, link: &str) -> Result<(), ()> {
    let (subject, text, tag) = match kind {
        Kind::Verification => (
            "Verify your email address",
            format!(
                "Verify your email address by opening this link:\n\n{link}\n\nIf you did not create an account, you can ignore this email.\n"
            ),
            "email-verification",
        ),
        Kind::Reset => (
            "Reset your password",
            format!(
                "Reset your password by opening this link:\n\n{link}\n\nThe link works for one hour. If you did not ask to reset your password, you can ignore this email.\n"
            ),
            "password-reset",
        ),
    };
    let request = EmailSendRequest {
        to: EmailAddresses::One(to.to_owned()),
        subject: subject.to_owned(),
        text: Some(text),
        html: None,
        reply_to: None,
        tags: Some(BTreeMap::from([("kind".to_owned(), tag.to_owned())])),
    };
    client.send(&request).await.map(|_| ()).map_err(|_| ())
}
