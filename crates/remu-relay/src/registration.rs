//! Giving a connection its desk ID.
//!
//! A desk with a key is challenged, proves the key, and is put online under
//! the ID that key owns. A desk without one (every version before 0.3) is lent
//! an ID nobody owns, which is all it ever had.

use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use remu_proto::{
    register_message, DeskKey, ErrorCode, IdStatus, PeerId, RegisterNonce, ServerToClient, Sig,
    PROTOCOL_VERSION,
};
use tracing::{debug, error, warn};

use crate::connection::{
    protocol_error, push, refuse, Conn, Identity, Refusal, CLOSE_POLICY, CLOSE_TRY_AGAIN_LATER,
};
use crate::registry::IdUnavailable;
use crate::turn::unix_now;

/// How long a desk has to answer its challenge. Signing takes well under a
/// millisecond; this is all network.
const PROOF_TIMEOUT: Duration = Duration::from_secs(30);

/// What a desk with a key registered with.
#[derive(Debug)]
pub(crate) struct Named {
    pub(crate) key: DeskKey,
    pub(crate) audience: String,
    pub(crate) preferred: Option<PeerId>,
    pub(crate) alias: Option<String>,
    /// Leave the ID to another connection that has it.
    pub(crate) yields: bool,
}

/// A desk that has named its key and has yet to prove it.
#[derive(Debug)]
pub(crate) struct Proving {
    nonce: RegisterNonce,
    issued: Instant,
    named: Named,
}

/// Asks a desk to prove the key it named.
pub(crate) fn challenge(
    ctx: &Conn,
    refused: &mut Option<Refusal>,
    proving: &mut Option<Proving>,
    named: Named,
) -> ControlFlow<()> {
    let hosts = &ctx.state.config.public_hosts;
    if !hosts.is_empty()
        && !hosts
            .iter()
            .any(|h| h.eq_ignore_ascii_case(&named.audience))
    {
        // A desk that dialled another name was led here by whoever holds that
        // name, who could then register as it.
        warn!(ip = %ctx.client.ip, "registration refused: meant for another relay");
        return refuse(
            ctx,
            refused,
            protocol_error(
                ErrorCode::Unauthorized,
                format!("this relay is {}; use that address", hosts.join(" or ")),
            ),
            CLOSE_POLICY,
            "wrong relay name",
        );
    }
    let nonce = RegisterNonce::random();
    *proving = Some(Proving {
        nonce,
        issued: Instant::now(),
        named,
    });
    push(ctx, ServerToClient::RegisterChallenge { nonce })
}

/// Checks the proof and puts the desk online under its key's ID.
///
/// `proving` was taken out of the connection, so a challenge is good for one
/// answer, right or wrong.
pub(crate) async fn prove(
    ctx: &Conn,
    me: &mut Option<Identity>,
    refused: &mut Option<Refusal>,
    proving: Option<Proving>,
    signature: &Sig,
) -> ControlFlow<()> {
    let Some(proving) = proving else {
        let (code, message) = if me.is_some() {
            (
                ErrorCode::AlreadyRegistered,
                "this connection already holds a peer id",
            )
        } else {
            (ErrorCode::NotRegistered, "no challenge is outstanding")
        };
        return push(ctx, protocol_error(code, message));
    };
    let Named {
        key,
        audience,
        preferred,
        alias,
        yields,
    } = proving.named;
    let message = register_message(&proving.nonce, &key, &audience);
    let proved =
        proving.issued.elapsed() <= PROOF_TIMEOUT && key.verify(&message, signature).is_ok();
    if !proved {
        warn!(ip = %ctx.client.ip, "registration refused: the desk did not prove its key");
        return refuse(
            ctx,
            refused,
            protocol_error(
                ErrorCode::Unauthorized,
                "the desk key's signature does not verify",
            ),
            CLOSE_POLICY,
            "bad signature",
        );
    }

    let state = &ctx.state;
    let claim = state.bindings.claim(
        key,
        preferred,
        ctx.client.key,
        unix_now(),
        || {
            let now = Instant::now();
            let wide = |region| state.new_ids_wide.allow_registration(region, now);
            let allowed = state.new_ids.allow_registration(ctx.client.key.site(), now)
                && ctx.client.key.region().is_none_or(wide);
            if !allowed {
                warn!(ip = %ctx.client.ip, "too many new desk IDs from this network; lending one");
            }
            allowed
        },
        |id| state.registry.is_online(id),
    );
    let Some(claim) = claim else {
        return lend(ctx, me, Some(key), preferred, alias);
    };
    if let Some(commit) = claim.commit {
        if !commit.done().await {
            // Never announced, so nobody was promised it.
            state.bindings.withdraw(key, claim.id);
            return lend(ctx, me, Some(key), preferred, alias);
        }
    }
    let handle = ctx.handle.clone();
    let online = state
        .registry
        .take_over(ctx.conn, claim.id, alias.clone(), handle, yields);
    if online.is_err() {
        return refuse(
            ctx,
            refused,
            protocol_error(
                ErrorCode::InUse,
                "another running copy of this desk is connected",
            ),
            CLOSE_TRY_AGAIN_LATER,
            "in use by another copy of this desk",
        );
    }
    welcome(ctx, me, claim.id, alias, Some(claim.status))
}

/// Puts a desk online under an ID no key owns: one without a key, or one with a
/// `key` the relay cannot bind an ID to just now.
pub(crate) fn lend(
    ctx: &Conn,
    me: &mut Option<Identity>,
    key: Option<DeskKey>,
    preferred: Option<PeerId>,
    alias: Option<String>,
) -> ControlFlow<()> {
    let state = &ctx.state;
    let lent = state.bindings.lend(key, unix_now(), |lendable| {
        state.registry.register(
            ctx.conn,
            preferred,
            alias.clone(),
            ctx.handle.clone(),
            lendable,
        )
    });
    match lent {
        Ok(id) => welcome(ctx, me, id, alias, key.map(|_| IdStatus::Temporary)),
        Err(IdUnavailable) => {
            error!("peer id space exhausted");
            push(
                ctx,
                protocol_error(ErrorCode::IdUnavailable, "no peer id is free; try again"),
            )
        }
    }
}

fn welcome(
    ctx: &Conn,
    me: &mut Option<Identity>,
    id: PeerId,
    alias: Option<String>,
    id_status: Option<IdStatus>,
) -> ControlFlow<()> {
    *ctx.identity.lock() = Some(id);
    *me = Some(Identity { id, alias });
    debug!(
        peer = %id,
        clients = ctx.state.registry.client_count(),
        ?id_status,
        "peer registered"
    );
    push(
        ctx,
        ServerToClient::Welcome {
            peer_id: id,
            protocol: PROTOCOL_VERSION,
            server: remu_proto::server_banner(),
            id_status,
        },
    )?;
    // Unasked, so a desk has servers before its first session; empty lists
    // when none are configured, so it can tell "none" from "not yet".
    push(ctx, ctx.state.config.ice.offer(id, unix_now()))
}
