#![cfg(test)]

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use serde_json::Value;

use crate::project_workspace::ProjectOwnerPool;
use crate::remote::{
    auth::{AuthenticatedDevice, DeviceRegistry},
    protocol::{Envelope, Message, Operation},
};

pub(super) fn phone(registry: &DeviceRegistry, project: &str) -> AuthenticatedDevice {
    let random = ring::rand::SystemRandom::new();
    let doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &random).unwrap();
    let key =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, doc.as_ref(), &random).unwrap();
    let public = URL_SAFE_NO_PAD.encode(key.public_key().as_ref());
    let record = registry
        .verify_pair_and_register(
            "token",
            "pair",
            "phone",
            &public,
            &URL_SAFE_NO_PAD.encode(
                key.sign(
                    &random,
                    &crate::remote::auth::pairing_proof_message(
                        &"a".repeat(64),
                        "token",
                        "pair",
                        "phone",
                        &public,
                    ),
                )
                .unwrap()
                .as_ref(),
            ),
            || true,
        )
        .unwrap();
    registry
        .set_permissions(
            &record.id,
            record.revision,
            vec![
                crate::remote::auth::Capability::Read,
                crate::remote::auth::Capability::Control,
            ],
            vec![project.into()],
        )
        .unwrap();
    let mut challenge = crate::remote::auth::DeviceChallenge::new("a".repeat(64)).unwrap();
    challenge
        .authenticate(
            registry,
            &record.id,
            &URL_SAFE_NO_PAD.encode(
                key.sign(&random, &challenge.proof_message(&record.id))
                    .unwrap()
                    .as_ref(),
            ),
        )
        .unwrap()
}

pub(super) fn request(
    pool: &ProjectOwnerPool,
    id: &str,
    operation: Operation,
    arguments: Value,
) -> Envelope {
    let mut req = Envelope::new(
        crate::remote::protocol::Channel::Control,
        Message::Request {
            operation,
            arguments,
        },
    );
    req.id = Some(id.into());
    req.project_id = Some(pool.active_context().project_id.clone());
    req.session_id = Some(pool.active_context().session_id.clone());
    req.required_owner = Some(pool.workspace_owner().into());
    req.expected_revision = Some(pool.workspace_revision());
    req
}
