//! Shared integration test utilities and common session helpers.

use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::outbound_sequencer::OutFrame;
use eve_server::router::client_wire::{
    dispatch_call_on_wire, ClientWireCallOutcome, ClientWireSession,
};
use eve_server::router::ServerContext;
use eve_testkit::client_contract::SemanticLookupContext;
use eve_testkit::client_harness::{
    extract_bound_id_from_wire_rep, ClientErrorResponse, ClientHarness, ClientWireExchange,
    ClientWireFrame, ClientWireFrameKind, ClientWireTransport,
};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

#[allow(dead_code)]
fn out_frame_to_wire_frame(
    f: OutFrame,
    wire_packet: PyRep,
    rpc_result: Option<&Result<PyRep, ClientErrorResponse>>,
) -> ClientWireFrame {
    let kind = match f {
        OutFrame::CallRsp { call_id, .. } => match rpc_result {
            Some(Ok(reply)) => ClientWireFrameKind::CallRsp {
                call_id,
                reply: reply.clone(),
            },
            Some(Err(err)) => ClientWireFrameKind::ErrorResponse {
                call_id,
                body: err.wire_body.clone(),
            },
            None => ClientWireFrameKind::CallRsp {
                call_id,
                reply: PyRep::None,
            },
        },
        OutFrame::SessionChange { frame } => ClientWireFrameKind::SessionChange { packet: frame },
        OutFrame::DoDestinyUpdate {
            epoch,
            stamp,
            has_set_state,
            updates,
            wait_for_bubble,
        } => ClientWireFrameKind::DoDestinyUpdate {
            epoch,
            stamp,
            has_set_state,
            updates,
            wait_for_bubble,
        },
        OutFrame::Notification { event, args } => {
            ClientWireFrameKind::Notification { event, args }
        }
        OutFrame::ServiceCall { method, args, .. } => {
            ClientWireFrameKind::Notification { event: method, args }
        }
    };
    ClientWireFrame { kind, wire_packet }
}

#[allow(dead_code)]
pub fn to_wire_exchange(out: ClientWireCallOutcome) -> ClientWireExchange {
    let rpc_result = match out.rpc_result {
        Ok(rep) => Ok(rep),
        Err(err) => Err(ClientErrorResponse {
            code: err.code,
            message: err.message,
            wire_body: out.error_wire_body.unwrap_or(PyRep::None),
            used_unmapped_custom_info_fallback: out.used_unmapped_custom_info_fallback,
        }),
    };
    let frames = out
        .out_frames
        .into_iter()
        .zip(out.wire_packets)
        .map(|(f, wire_packet)| out_frame_to_wire_frame(f, wire_packet, Some(&rpc_result)))
        .collect();
    ClientWireExchange {
        rpc_result,
        frames,
        marshal_errors: out.marshal_errors,
    }
}

/// Persistent `ClientWireTransport` backed by `eve_server::router::client_wire::ClientWireSession` (`C-2`).
#[allow(dead_code)]
pub struct ServerWireTransport<'c> {
    pub inner: ClientWireSession<'c>,
}

impl<'c> ClientWireTransport for ServerWireTransport<'c> {
    fn send_wire_call<'a>(
        &'a mut self,
        service: &'a str,
        bound_id: Option<u64>,
        method: &'a str,
        args: &'a [PyRep],
        kwargs: &'a HashMap<String, PyRep>,
    ) -> Pin<Box<dyn Future<Output = ClientWireExchange> + Send + 'a>> {
        Box::pin(async move {
            let out = self
                .inner
                .call_wire(service, bound_id, method, args, kwargs)
                .await;
            to_wire_exchange(out)
        })
    }

    fn semantic_lookup(&self) -> Option<SemanticLookupContext<'_>> {
        Some(SemanticLookupContext {
            sde: &self.inner.ctx.sde,
            db: &self.inner.ctx.db,
        })
    }

    fn rpc_access(
        &self,
        service: &str,
        bound_id: Option<u64>,
        method: &str,
    ) -> Option<eve_testkit::client_harness::RpcAccessMode> {
        self.inner
            .ctx
            .lookup_rpc_access_for_session(&self.inner.session, service, bound_id, method)
            .map(|access| match access {
                eve_server::router::rpc_registry::RpcAccess::Read => {
                    eve_testkit::client_harness::RpcAccessMode::Read
                }
                eve_server::router::rpc_registry::RpcAccess::Write => {
                    eve_testkit::client_harness::RpcAccessMode::Write
                }
            })
    }

    fn drain_pending_frames(&mut self) -> Vec<ClientWireFrame> {
        let (out_frames, wire_packets) = self.inner.drain_pending_frames();
        out_frames
            .into_iter()
            .zip(wire_packets)
            .map(|(f, wire_packet)| out_frame_to_wire_frame(f, wire_packet, None))
            .collect()
    }
}

/// Single-call borrowed `ClientWireTransport` over `(&ServerContext, &mut SessionState)` (`C-2`).
#[allow(dead_code)]
pub struct SessionBorrowWireTransport<'s, 'c> {
    pub ctx: &'c ServerContext,
    pub session: &'s mut SessionState,
    pub preserve_char_notifications: bool,
}

impl<'s, 'c> ClientWireTransport for SessionBorrowWireTransport<'s, 'c> {
    fn send_wire_call<'a>(
        &'a mut self,
        service: &'a str,
        bound_id: Option<u64>,
        method: &'a str,
        args: &'a [PyRep],
        kwargs: &'a HashMap<String, PyRep>,
    ) -> Pin<Box<dyn Future<Output = ClientWireExchange> + Send + 'a>> {
        Box::pin(async move {
            let saved_session_notifs = std::mem::take(&mut self.session.notifications);
            let saved_char_notifs = self
                .session
                .character_id
                .filter(|&cid| cid != 0)
                .map(|cid| self.ctx.drain_notifications_for_char(cid))
                .unwrap_or_default();
            let out = dispatch_call_on_wire(
                self.ctx,
                self.session,
                service,
                bound_id,
                method,
                args,
                kwargs,
            )
            .await;
            let mut restored_session = saved_session_notifs;
            if self.preserve_char_notifications {
                restored_session.extend(out.notifications.iter().cloned());
            }
            self.session.notifications = restored_session;
            let mut restored_char = saved_char_notifs;
            if self.preserve_char_notifications {
                restored_char.extend(out.drained_char_notifications.iter().cloned());
            }
            if !restored_char.is_empty() {
                self.ctx.restore_pending_notifications(restored_char);
            }
            to_wire_exchange(out)
        })
    }

    fn semantic_lookup(&self) -> Option<SemanticLookupContext<'_>> {
        Some(SemanticLookupContext {
            sde: &self.ctx.sde,
            db: &self.ctx.db,
        })
    }

    fn rpc_access(
        &self,
        service: &str,
        bound_id: Option<u64>,
        method: &str,
    ) -> Option<eve_testkit::client_harness::RpcAccessMode> {
        self.ctx
            .lookup_rpc_access_for_session(self.session, service, bound_id, method)
            .map(|access| match access {
                eve_server::router::rpc_registry::RpcAccess::Read => {
                    eve_testkit::client_harness::RpcAccessMode::Read
                }
                eve_server::router::rpc_registry::RpcAccess::Write => {
                    eve_testkit::client_harness::RpcAccessMode::Write
                }
            })
    }
}

/// Opens a new persistent [`ClientHarness`] on the exact client wire path for `session_id` (`C-2`).
#[allow(dead_code)]
pub fn new_wire_harness<'c>(
    ctx: &'c ServerContext,
    session_id: u64,
) -> ClientHarness<ServerWireTransport<'c>> {
    ensure_quasar_tap_hook_installed(ctx);
    ClientHarness::new(ServerWireTransport {
        inner: ClientWireSession::new(ctx, session_id),
    })
}

/// Wraps an existing `SessionState` in a persistent [`ClientHarness`] on the wire path (`C-2`).
#[allow(dead_code)]
pub fn wrap_wire_harness<'c>(
    ctx: &'c ServerContext,
    session: SessionState,
) -> ClientHarness<ServerWireTransport<'c>> {
    ensure_quasar_tap_hook_installed(ctx);
    ClientHarness::new(ServerWireTransport {
        inner: ClientWireSession::from_session(ctx, session),
    })
}

/// Wraps borrowed `(&ServerContext, &mut SessionState)` in a wire [`ClientHarness`] (`C-2`).
#[allow(dead_code)]
pub fn borrow_wire_harness<'s, 'c>(
    ctx: &'c ServerContext,
    session: &'s mut SessionState,
) -> ClientHarness<SessionBorrowWireTransport<'s, 'c>> {
    ensure_quasar_tap_hook_installed(ctx);
    ClientHarness::new(SessionBorrowWireTransport {
        ctx,
        session,
        preserve_char_notifications: false,
    })
}

/// Builds a two-session owner/observer fixture over `wrap_wire_harness`, recording
/// `(session_id, stamp, action, entity_id)` for every `DoDestinyUpdate` (`GH #1077 §C`).
#[allow(dead_code)]
pub fn owner_observer_fixture<'c>(
    ctx: &'c ServerContext,
    owner_session: SessionState,
    observer_session: SessionState,
) -> eve_testkit::destiny_invariants::OwnerObserverFixture<ServerWireTransport<'c>> {
    let owner_sid = owner_session.session_id;
    let observer_sid = observer_session.session_id;
    eve_testkit::destiny_invariants::OwnerObserverFixture::new(
        owner_sid,
        wrap_wire_harness(ctx, owner_session),
        observer_sid,
        wrap_wire_harness(ctx, observer_session),
    )
}

/// Fixed virtual-clock base (Unix seconds) shared by time-dependent integration tests.
#[allow(dead_code)]
pub const TEST_CLOCK_BASE_UNIX: u64 = 1_800_000_000;

/// Pins `ctx` to a deterministic, non-drifting virtual clock (`T-7`) so assertions on
/// server-produced timestamps never race the host wall clock across a second boundary.
/// Time then only moves via `ctx.advance_secs` / explicit tick deltas.
#[allow(dead_code)]
pub fn pin_clock(ctx: &ServerContext) {
    ensure_quasar_tap_hook_installed(ctx);
    ctx.set_clock(std::sync::Arc::new(eve_db::VirtualServerClock::with_fixed_base(
        TEST_CLOCK_BASE_UNIX,
    )));
}

#[allow(dead_code)]
pub async fn login_pilot(
    ctx: &ServerContext,
    sess: &mut SessionState,
    username: &str,
    password: &str,
) {
    let kw = HashMap::new();
    let mut harness = borrow_wire_harness(ctx, sess);
    harness
        .call_ok(
            "authentication",
            None,
            "Login",
            &[
                PyRep::String(username.into()),
                PyRep::String(password.into()),
            ],
            &kw,
        )
        .await;
}

/// Ensures the session pilot has 8 launched Core Scanner Probes in the current system (fitting a Core Probe
/// Launcher I + 8 Core Scanner Probe I on the active ship and firing it via `dogmaIM.Activate` when needed),
/// then places all probes around `center` with `range_m` and runs the catalog `scanMgr.RequestScans`.
/// Returns the scan result rows (KeyVal per signature).
#[allow(dead_code)]
pub async fn probe_scan(ctx: &ServerContext, sess: &mut SessionState, center: glam::DVec3, range_m: f64) -> Vec<PyRep> {
    let kw = HashMap::new();
    let (char_id, sys_id, ship_id) = (sess.character_id.unwrap(), sess.solar_system_id.unwrap(), sess.ship_id.unwrap());
    let active = |ctx: &ServerContext| -> Vec<i64> {
        let mut ids: Vec<i64> = eve_server::probe_test_helpers::probes_snapshot(ctx)
            .into_values()
            .filter(|p| p.owner_char_id == char_id && p.solar_system_id == sys_id && p.state != 0)
            .map(|p| p.probe_id)
            .collect();
        ids.sort_unstable();
        ids
    };
    if active(ctx).is_empty() {
        let launcher_id = ctx.db.with_mut_snapshot(|snap| {
            let skills = snap.skills.entry(char_id).or_default();
            for sid in [3402_u32, 3412, 3413, 3426] {
                skills.insert(sid, eve_db::TrainedSkillRecord { type_id: sid, level: 5, skill_points: 256_000.0 });
            }
            let ids = [snap.next_entity_id + 1, snap.next_entity_id + 2];
            snap.next_entity_id += 2;
            for (iid, tid, qty) in [(ids[0], 17938_u32, 1), (ids[1], 30013, 8)] {
                snap.items.insert(iid, eve_db::InventoryItemRecord {
                    item_id: iid, type_id: tid, owner_id: char_id, location_id: ship_id,
                    flag: eve_db::InventoryFlag::HiSlot2, quantity: qty, singleton: qty == 1, ..Default::default()
                });
            }
            ids[0]
        });
        ctx.invalidate_ship_fitting(ship_id);
        let mut harness = borrow_wire_harness(ctx, sess);
        harness
            .call_ok("dogmaIM", None, "Activate", &[PyRep::Integer(launcher_id), PyRep::String("launchScanners".into()), PyRep::None, PyRep::Integer(0)], &kw)
            .await;
    }
    let d = range_m * 0.4;
    let offs = [glam::DVec3::ZERO, glam::DVec3::X * d, -glam::DVec3::X * d, glam::DVec3::Y * d, -glam::DVec3::Y * d, glam::DVec3::Z * d, -glam::DVec3::Z * d, glam::DVec3::splat(d * 0.5)];
    let dict = PyRep::Dict(active(ctx).iter().enumerate().map(|(i, &pid)| {
        let p = center + offs[i % offs.len()];
        (PyRep::Integer(pid), PyRep::keyval([
            ("pos", PyRep::Tuple(vec![PyRep::Real(p.x), PyRep::Real(p.y), PyRep::Real(p.z)])),
            ("scanRange", PyRep::Real(range_m)),
        ]))
    }).collect());
    let mut harness = borrow_wire_harness(ctx, sess);
    let bound = harness.call_ok("scanMgr", None, "GetSystemScanMgr", &[], &kw).await;
    let bound_id = extract_bound_id_from_wire_rep(&bound);
    match harness.call_ok("scanMgr", bound_id, "RequestScans", &[dict], &kw).await {
        PyRep::List(rows) => rows,
        other => panic!("scanMgr.RequestScans must return a row list, got {other:?}"),
    }
}

/// Field of the `scanMgr.RequestScans` row for `sig_id`.
#[allow(dead_code)]
pub fn scan_row_field(rows: &[PyRep], sig_id: &str, key: &str) -> PyRep {
    rows.iter()
        .find(|r| r.dict_get("signatureID").and_then(|v| v.as_str()) == Some(sig_id))
        .and_then(|r| r.dict_get(key).cloned())
        .unwrap_or_else(|| panic!("scan row {sig_id} missing {key}"))
}

/// Clears all escort waves (`1..=total_waves`) of an incursion site via `on_incursion_boss_destroyed`
/// so its final-wave boss spawns in space and is eligible for site completion.
#[allow(dead_code)]
pub async fn clear_incursion_site_escort_waves(
    ctx: &ServerContext,
    solar_system_id: u32,
    site_id: &str,
) -> i64 {
    let sys_handle = ctx.systems.get_or_spawn(solar_system_id);
    for _ in 0..6 {
        let (escorts, done, boss_bid) = eve_server::services::pve_special_sites::with_pve_special_reg(ctx, |reg| {
            let site = reg
                .incursions
                .values()
                .flat_map(|inc| &inc.sites)
                .find(|s| s.site_id == site_id)
                .unwrap_or_else(|| panic!("incursion site {site_id} not found"));
            let pending: Vec<i64> = site
                .escort_spawns
                .iter()
                .filter(|e| !e.destroyed)
                .map(|e| e.npc_ball_id)
                .collect();
            let wave_done = reg
                .incursion_site_waves
                .get(site_id)
                .is_none_or(|w| w.current_wave >= w.total_waves)
                && pending.is_empty();
            (pending, wave_done, site.boss_npc_ball_id)
        });
        if done {
            return boss_bid;
        }
        for ebid in escorts {
            let _ = sys_handle.remove_ball(ebid).await;
            let _ = eve_server::services::pve_incursion_sites::on_incursion_boss_destroyed(
                ctx,
                solar_system_id,
                ebid,
                None,
            )
            .await;
        }
    }
    panic!("failed to clear escort waves for incursion site {site_id}");
}

#[allow(dead_code)]
pub fn seed_fast_checkout_plex_offer(ctx: &ServerContext, user_id: u64, offer_id: u32, plex_qty: u32, price_cents: u64) {
    use eve_server::services::quasar_payment_store_types::{
        add_user_quick_pay_token, save_store_catalog, PaymentTokenRecord, StoreCatalog,
        StoreCategory, StoreOffer, StoreProduct,
    };
    ctx.db.with_mut_snapshot(|snap| {
        save_store_catalog(
            snap,
            &StoreCatalog {
                categories: vec![StoreCategory { id: 1, name: "PLEX".into(), description: "PLEX Packs".into() }],
                products: vec![StoreProduct {
                    id: 101,
                    name: format!("{plex_qty} PLEX"),
                    description: format!("{plex_qty} PLEX"),
                    type_id: 44_992,
                    quantity: plex_qty,
                    ..Default::default()
                }],
                offers: vec![StoreOffer {
                    id: offer_id,
                    name: format!("{plex_qty} PLEX"),
                    description: format!("{plex_qty} PLEX"),
                    category_id: 1,
                    price_plex: 0,
                    product_ids: vec![101],
                    targeted: false,
                    price_cents: Some(price_cents),
                    currency: Some("USD".into()),
                    product_quantities: Default::default(),
                }],
            },
        );
    });
    add_user_quick_pay_token(
        &ctx.db,
        &ctx.quasar_gateway.pending_notices,
        user_id,
        PaymentTokenRecord {
            id: 1,
            user_id,
            token_str: "tok_quick_1".into(),
            is_quick_pay: true,
            consumed: false,
        },
    );
}

/// GM pilot flown into space purely through client RPCs and GM slash commands.
#[allow(dead_code)]
pub struct LivePilot {
    pub sess: SessionState,
    pub char_id: i64,
    pub ship_id: i64,
    /// `beyonce` bound object for the current solar system (`beyonce.MachoBindObject`).
    pub beyonce: u64,
}

/// Dispatches a GM `slash.SlashCmd` and panics with the command text on failure.
#[allow(dead_code)]
pub async fn slash_cmd(ctx: &ServerContext, sess: &mut SessionState, cmd: &str) -> PyRep {
    let mut harness = ClientHarness::new(SessionBorrowWireTransport {
        ctx,
        session: sess,
        preserve_char_notifications: true,
    });
    harness
        .call(
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String(cmd.into())],
            &HashMap::new(),
        )
        .await
        .unwrap_or_else(|e| panic!("{cmd} failed: {e:?}"))
}

/// Provisions a GM account docked in Jita 4-4, creates `ship_type_id` with `/createitem`, boards it
/// (`ship.Board`), undocks (`stationSvc.Undock`) and teleports to `sys_id` with `/tr` (lands at 10 km on X).
#[allow(dead_code)]
pub async fn gm_pilot_in_space(ctx: &ServerContext, sess_id: u64, char_id: i64, ship_type_id: u32, sys_id: u32) -> LivePilot {
    let kw = HashMap::new();
    let user = format!("live{char_id}");
    let pass = format!("{user}-secret");
    ctx.db.provision_gm_account(&user, &pass, char_id, &format!("Live Pilot {char_id}"));
    let mut harness = new_wire_harness(ctx, sess_id);
    harness
        .call_ok(
            "authentication",
            None,
            "Login",
            &[PyRep::String(user), PyRep::String(pass)],
            &kw,
        )
        .await;
    harness
        .call_ok("charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(char_id)], &kw)
        .await;
    let created = harness
        .call_ok(
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String(format!("/createitem {ship_type_id} 1"))],
            &kw,
        )
        .await;
    let ship_id = created.dict_get("itemID").and_then(|v| v.as_i64()).expect("/createitem itemID");
    let required: Vec<u32> = ctx.sde.types.get(&ship_type_id).map(|t| {
        [182_u16, 183, 184, 1285, 1289, 1290].iter().filter_map(|a| t.default_attributes.get(a)).map(|v| v.round() as u32).filter(|&s| s > 0).collect()
    }).unwrap_or_default();
    for skill_id in required {
        harness
            .call_ok(
                "slash",
                None,
                "SlashCmd",
                &[PyRep::String(format!("/giveskill {skill_id} 5"))],
                &kw,
            )
            .await;
    }
    ctx.advance_secs(31);
    harness
        .call_ok("ship", None, "Board", &[PyRep::Integer(ship_id)], &kw)
        .await;
    ctx.advance_secs(31);
    harness.call_ok("stationSvc", None, "Undock", &[], &kw).await;
    harness
        .call_ok(
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String(format!("/tr {sys_id}"))],
            &kw,
        )
        .await;
    harness.transport_mut().inner.session.ship_id = Some(ship_id);
    let bind = harness
        .call_ok(
            "beyonce",
            None,
            "MachoBindObject",
            &[PyRep::Integer(i64::from(sys_id)), PyRep::None],
            &kw,
        )
        .await;
    let beyonce = extract_bound_id_from_wire_rep(&bind).expect("beyonce bound id");
    // Break undock / teleport protection on Destiny's simulation-tick clock (`Undock` sets 30
    // ticks of undock invuln that same-system `/tr` keeps, and `ctx.advance_secs` alone does not
    // tick Destiny simulation seconds), then restore `Stop` with zero velocity before draining.
    harness
        .call_ok("beyonce", Some(beyonce), "CmdSetSpeedFraction", &[PyRep::Real(1.0)], &kw)
        .await;
    harness
        .call_ok("beyonce", Some(beyonce), "CmdStop", &[], &kw)
        .await;
    ctx.advance_secs(31);
    let mut sess = harness.into_transport().inner.into_session();
    sess.live_notify_listener = false;
    let _ = sess.drain_notifications();
    let _ = ctx.drain_notifications_for_char(char_id);
    LivePilot { sess, char_id, ship_id, beyonce }
}

/// Creates `qty` x `type_id` in the pilot's cargo (`/createitem`) and moves the stack into `flag` of the
/// active ship through `invbroker.Add`; returns the moved item id.
#[allow(dead_code)]
pub async fn stock_ship_bay(ctx: &ServerContext, p: &mut LivePilot, type_id: u32, qty: i32, flag: i64) -> i64 {
    let created = slash_cmd(ctx, &mut p.sess, &format!("/createitem {type_id} {qty}")).await;
    let item_id = created.dict_get("itemID").and_then(|v| v.as_i64()).expect("/createitem itemID");
    let mut harness = borrow_wire_harness(ctx, &mut p.sess);
    harness
        .call(
            "invbroker",
            None,
            "Add",
            &[PyRep::Integer(item_id), PyRep::Integer(p.ship_id), PyRep::Integer(flag)],
            &HashMap::new(),
        )
        .await
        .unwrap_or_else(|e| panic!("invbroker.Add {type_id} -> flag {flag} failed: {e:?}"));
    item_id
}

/// Flies the pilot's ship to `dest` with `beyonce.CmdGotoPoint`, stepping the system actor until within
/// 500 m (or past closest approach), then `beyonce.CmdStop`; returns the final ball position.
#[allow(dead_code)]
pub async fn fly_to(ctx: &ServerContext, p: &mut LivePilot, dest: glam::DVec3) -> glam::DVec3 {
    let kw = HashMap::new();
    let sys = ctx.systems.get_or_spawn(p.sess.solar_system_id.expect("in space"));
    let mut harness = borrow_wire_harness(ctx, &mut p.sess);
    harness
        .call_ok(
            "beyonce",
            Some(p.beyonce),
            "CmdGotoPoint",
            &[PyRep::Real(dest.x), PyRep::Real(dest.y), PyRep::Real(dest.z)],
            &kw,
        )
        .await;
    let mut best = f64::MAX;
    for _ in 0..600 {
        sys.step_manual(1.0).await.unwrap();
        let d = sys.get_ball_snapshot(p.ship_id).await.unwrap().expect("ship ball").1.position.distance(dest);
        if d < 500.0 || d > best {
            break;
        }
        best = d;
    }
    harness
        .call_ok("beyonce", Some(p.beyonce), "CmdStop", &[], &kw)
        .await;
    for _ in 0..10 {
        sys.step_manual(1.0).await.unwrap();
    }
    sys.get_ball_snapshot(p.ship_id).await.unwrap().expect("ship ball").1.position
}

/// RAII teardown guard that runs world-state invariants and Persist-Reload Equivalence (PRE)
/// checks on drop when `!std::thread::panicking()`, unless explicitly opted out (`G-07`).
#[allow(dead_code)]
pub struct TeardownInvariantGuard<'a> {
    ctx: &'a ServerContext,
    opt_out: bool,
}

impl<'a> TeardownInvariantGuard<'a> {
    #[allow(dead_code)]
    pub fn new(ctx: &'a ServerContext) -> Self {
        ensure_quasar_tap_hook_installed(ctx);
        Self {
            ctx,
            opt_out: false,
        }
    }

    /// Opts out of teardown invariant and PRE verification (only for intentional corruption tests).
    #[allow(dead_code)]
    pub fn opt_out_for_intentional_corruption(mut self) -> Self {
        self.opt_out = true;
        self
    }

    /// Mutably opts out of teardown invariant and PRE verification on an existing guard.
    #[allow(dead_code)]
    pub fn set_intentional_corruption_opt_out(&mut self, opt_out: bool) {
        self.opt_out = opt_out;
    }
}

impl Drop for TeardownInvariantGuard<'_> {
    fn drop(&mut self) {
        if !self.opt_out && !std::thread::panicking() {
            assert_pre_check_strict(self.ctx);
        }
    }
}

/// Returns a [`TeardownInvariantGuard`] bound to `ctx` (`G-07`).
#[allow(dead_code)]
pub fn teardown_guard(ctx: &ServerContext) -> TeardownInvariantGuard<'_> {
    TeardownInvariantGuard::new(ctx)
}

/// Runs world-state teardown invariants (`#908`, `#947`) and Persist-Reload Equivalence (PRE)
/// checks (enabled by default unless `EVOMU_PRE_CHECK=0`, `G-07`).
#[allow(dead_code)]
pub fn assert_teardown_invariants(ctx: &ServerContext) {
    ensure_quasar_tap_hook_installed(ctx);
    eve_testkit::pre_check::assert_world_and_pre_guards(&ctx.db, Some(&ctx.sde), false);
}

/// Unconditionally runs world-state teardown invariants, Persist-Reload Equivalence (PRE), and
/// `SnapshotDirtyHints` fast-path equivalence checks (`#908`).
#[allow(dead_code)]
pub fn assert_pre_check_strict(ctx: &ServerContext) {
    ensure_quasar_tap_hook_installed(ctx);
    eve_testkit::pre_check::assert_world_and_pre_guards(&ctx.db, Some(&ctx.sde), true);
}

/// Installs the live `quasar_tap` hook on `ctx.quasar_gateway.handle_public_request` (`G-06`, `#1583`).
#[allow(dead_code)]
pub fn ensure_quasar_tap_hook_installed(ctx: &ServerContext) {
    ctx.quasar_gateway
        .install_quasar_tap_hook(run_strict_quasar_tap_hook);
}

fn run_strict_quasar_tap_hook(
    descriptors: &eve_proto::quasar::QuasarDescriptorRegistry,
    request_type: &str,
    status_code: u32,
    response_payload: Option<&eve_proto::quasar::GoogleAny>,
    emitted_notices: &[eve_proto::quasar::GoogleAny],
) {
    static RATCHET: std::sync::OnceLock<eve_testkit::quasar_tap::QuasarTapRatchet> =
        std::sync::OnceLock::new();
    let ratchet = RATCHET.get_or_init(|| {
        eve_testkit::quasar_tap::QuasarTapRatchet::load_default()
            .expect("load quasar_tap_ratchet.json")
    });
    let mut rsp_for_norm = eve_proto::quasar::EvePublicResponse {
        status_code,
        payload: response_payload.cloned(),
        ..Default::default()
    };
    eve_quasar_grpc::quasar_grpc::normalize_quasar_client_response(descriptors, &mut rsp_for_norm);
    let violations = eve_testkit::quasar_tap::tap_exchange(
        descriptors,
        request_type,
        status_code,
        rsp_for_norm.payload.as_ref(),
        emitted_notices,
    );
    eve_testkit::quasar_tap::assert_quasar_tap_ratchet(&violations, ratchet).unwrap_or_else(|e| {
        panic!("Live Quasar tap violation on `{request_type}` (status {status_code}): {e}")
    });
}

/// Runs the strict Quasar protobuf decode & PB-4 response-pairing tap (`#911`, `#893`, `#936`)
/// on a public gateway request/response exchange and any drained notice payloads.
#[allow(dead_code)]
pub fn tap_quasar_exchange(
    ctx: &ServerContext,
    request_type: &str,
    rsp: &eve_proto::quasar::EvePublicResponse,
    notices: &[eve_proto::quasar::GoogleAny],
) -> Vec<eve_testkit::quasar_tap::QuasarTapViolation> {
    ensure_quasar_tap_hook_installed(ctx);
    eve_testkit::quasar_tap::tap_exchange(
        &ctx.quasar_gateway.descriptors,
        request_type,
        rsp.status_code,
        rsp.payload.as_ref(),
        notices,
    )
}

/// Grants any missing SDE prerequisite skills for `char_id`'s active ship and fitted modules so
/// demo-seeded or cloned pilots satisfy [`assert_it_legal_fixture`].
#[allow(dead_code)]
pub fn grant_legal_active_ship_skills(ctx: &ServerContext, char_id: i64) {
    ctx.db.with_mut_snapshot(|snap| {
        eve_testkit::legal_fixture::ensure_legal_active_ship_skills_in_snap(
            snap, &ctx.sde, char_id,
        );
    });
}

/// Seeds a legal DB-backed player corp membership/role/alliance and syncs `sess` from DB.
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)]
pub fn sync_legal_corp_member(
    ctx: &ServerContext,
    sess: &mut SessionState,
    char_id: i64,
    corp_id: i64,
    corp_name: &str,
    ticker: &str,
    is_ceo: bool,
    roles: u64,
    alliance_id: Option<i64>,
) {
    eve_testkit::legal_fixture::seed_legal_corp_member(
        &ctx.db,
        char_id,
        corp_id,
        corp_name,
        ticker,
        is_ceo,
        roles,
        alliance_id,
    );
    grant_legal_active_ship_skills(ctx, char_id);
    ctx.sync_session(sess);
}

/// Updates DB `member_roles` for `char_id` in `corp_id` and syncs `sess` from DB.
#[allow(dead_code)]
pub fn set_legal_corp_roles(
    ctx: &ServerContext,
    sess: &mut SessionState,
    char_id: i64,
    corp_id: i64,
    roles: u64,
) {
    eve_testkit::legal_fixture::set_legal_corp_roles(&ctx.db, char_id, corp_id, roles);
    ctx.sync_session(sess);
}

/// Builds a [`eve_testkit::legal_fixture::FixtureSessionView`] from an integration-test session.
#[allow(dead_code)]
pub fn fixture_session_view(
    ctx: &ServerContext,
    sess: &SessionState,
) -> eve_testkit::legal_fixture::FixtureSessionView {
    eve_testkit::legal_fixture::FixtureSessionView {
        session_id: sess.session_id,
        user_id: sess.user_id,
        character_id: sess.character_id,
        corporation_id: sess.corporation_id,
        alliance_id: sess.alliance_id,
        station_id: sess.station_id,
        structure_id: sess.structure_id,
        solar_system_id: sess.solar_system_id,
        ship_id: sess.ship_id,
        corp_role: sess.corp_role,
        fleet_id: sess.fleet_id,
        role: sess.role,
        now_unix: Some(ctx.now_unix()),
    }
}

/// Verifies that `sess` and DB backing state form a legal EVE test fixture (`#1540`).
#[allow(dead_code)]
pub fn assert_it_legal_fixture(
    ctx: &ServerContext,
    context_label: &str,
    sess: &SessionState,
    require_player_corp: bool,
    expected_corp_roles: u64,
) {
    let view = fixture_session_view(ctx, sess);
    let exp = eve_testkit::legal_fixture::LegalFixtureExpectation {
        require_player_corp,
        expected_corp_roles,
        ..Default::default()
    };
    ctx.db.with_snapshot(|snap| {
        eve_testkit::legal_fixture::assert_legal_fixture(context_label, snap, &ctx.sde, &view, &exp);
    });
}

/// Builds a [`SessionState`] faithfully from DB (`characters`, `accounts`, `corporations`, and
/// `ServerContext::sync_session`) so `user_id`, `character_id`, `role`, `corporation_id`,
/// `alliance_id`, `corp_role`, `fleet_id`, location, and `ship_id` match DB state on first RPC.
#[allow(dead_code)]
pub fn session_for_character(ctx: &ServerContext, session_id: u64, char_id: i64) -> SessionState {
    let mut sess = SessionState::new(session_id);
    let found = ctx.db.with_snapshot(|snap| {
        let ch = snap.characters.get(&char_id)?;
        let role = snap
            .accounts
            .values()
            .find(|a| a.user_id == ch.user_id)
            .map(|a| a.role)
            .unwrap_or(eve_machonet::service_roles::ROLE_PLAYER_DEFAULT);
        Some((ch.user_id, role, ch.corporation_id, ch.alliance_id, ch.fleet_id))
    });
    if let Some((user_id, role, corp_id, alliance_id, fleet_id)) = found {
        sess.user_id = Some(user_id);
        sess.character_id = Some(char_id);
        sess.role = role;
        sess.corporation_id = (corp_id > 0).then_some(corp_id);
        sess.alliance_id = alliance_id;
        sess.fleet_id = fleet_id;
        ctx.sync_session(&mut sess);
    } else {
        sess.character_id = Some(char_id);
    }
    sess
}

/// Ensures `spec.char_id` has legal DB backing (unbanned account, valid corp/roles, docked vs
/// space consistency, owned active ship, and prerequisite skills) and returns a synced
/// [`SessionState`] via [`session_for_character`].
#[allow(dead_code)]
pub fn ensure_legal_test_pilot(
    ctx: &ServerContext,
    session_id: u64,
    spec: &eve_testkit::legal_fixture::LegalTestPilotSpec<'_>,
) -> SessionState {
    eve_testkit::legal_fixture::ensure_legal_test_pilot(&ctx.db, &ctx.sde, spec);
    session_for_character(ctx, session_id, spec.char_id)
}

fn ensure_role_scoped_pilot_session(
    ctx: &ServerContext,
    session_id: u64,
    is_gm: bool,
    mut spec: eve_testkit::legal_fixture::LegalTestPilotSpec<'_>,
) -> SessionState {
    spec.min_account_role |= if is_gm {
        eve_machonet::service_roles::ROLE_GM_DEFAULT
    } else {
        eve_machonet::service_roles::ROLE_PLAYER_DEFAULT
    };
    let mut sess = ensure_legal_test_pilot(ctx, session_id, &spec);
    if !is_gm {
        sess.role = (sess.role & !eve_machonet::service_roles::ROLE_GM_MASK)
            | eve_machonet::service_roles::ROLE_PLAYER_DEFAULT;
    }
    sess
}

/// Ensures a legal DB-backed pilot and returns a synced [`SessionState`] suitable for
/// `publicGatewaySvc` and general integration RPC tests (`is_gm = false` strips GM bits from the
/// returned session even if the underlying account previously received GM flags).
#[allow(dead_code)]
pub fn gateway_session(
    ctx: &ServerContext,
    session_id: u64,
    char_id: i64,
    corp_id: Option<i64>,
    is_gm: bool,
) -> SessionState {
    ensure_role_scoped_pilot_session(
        ctx,
        session_id,
        is_gm,
        eve_testkit::legal_fixture::LegalTestPilotSpec {
            char_id,
            corporation_id: corp_id,
            ..Default::default()
        },
    )
}

/// Ensures a legal DB-backed pilot docked at `station_id` and returns a synced [`SessionState`].
#[allow(dead_code)]
pub fn station_pilot_session(
    ctx: &ServerContext,
    session_id: u64,
    char_id: i64,
    corp_id: Option<i64>,
    station_id: i64,
    is_gm: bool,
) -> SessionState {
    ensure_role_scoped_pilot_session(
        ctx,
        session_id,
        is_gm,
        eve_testkit::legal_fixture::LegalTestPilotSpec {
            char_id,
            corporation_id: corp_id,
            location: eve_testkit::legal_fixture::PilotLocationSpec::Station {
                station_id,
                solar_system_id: None,
            },
            ..Default::default()
        },
    )
}

/// Ensures a legal DB-backed pilot undocked in `solar_system_id` flying `ship_type_id` (defaulting
/// to Rifter `587` when `None` and no owned ship exists) and returns a synced [`SessionState`].
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub fn space_pilot_session(
    ctx: &ServerContext,
    session_id: u64,
    char_id: i64,
    corp_id: Option<i64>,
    solar_system_id: u32,
    ship_type_id: Option<u32>,
    is_gm: bool,
) -> SessionState {
    ensure_role_scoped_pilot_session(
        ctx,
        session_id,
        is_gm,
        eve_testkit::legal_fixture::LegalTestPilotSpec {
            char_id,
            corporation_id: corp_id,
            location: eve_testkit::legal_fixture::PilotLocationSpec::InSpace { solar_system_id },
            ship_type_id,
            ..Default::default()
        },
    )
}

/// Side-by-side pair of completely isolated [`eve_server::router::TestContext`] instances
/// (`left` and `right`) in the same OS process (`#1583` Track 1).
///
/// Reuses [`eve_testkit::process_global_ratchet::TwoContextPair`] and lives under `tests/it/`
/// because `eve-server` depends on `eve-testkit` in `[dev-dependencies]`, so `eve-testkit` itself
/// cannot expose `ServerContext`-typed helpers without a dependency cycle.
#[allow(dead_code)]
pub struct TwoServerContexts {
    pair: eve_testkit::process_global_ratchet::TwoContextPair<eve_server::router::TestContext>,
}

#[allow(dead_code)]
impl TwoServerContexts {
    /// Constructs two independent in-memory demo-seeded `TestContext` instances with pinned virtual
    /// clocks without consulting `EVOMU_DB_PATH`, `EVOMU_SNAPSHOT_PATH`, or
    /// `EVOMU_DISABLE_DEMO_SEED`, and verifies distinct `ServerContext::instance_id` and
    /// `WorldRepository::instance_id`.
    pub fn new() -> Self {
        let (left_sde, right_sde) = {
            let _env_guard = eve_testkit::lock_test_env_read();
            (
                std::sync::Arc::new(eve_testkit::TestSde::with_canonical_seed()),
                std::sync::Arc::new(eve_testkit::TestSde::with_canonical_seed()),
            )
        };
        let repos =
            eve_testkit::process_global_ratchet::TwoRepositoryPair::with_demo_seed_with_sdes(
                left_sde,
                right_sde,
            );
        Self::build_isolated(repos, true)
    }

    /// Constructs two empty in-memory `TestContext` instances backed by distinct empty
    /// `WorldRepository::new_in_memory()` stores and default `SdeRegistry` instances.
    pub fn new_empty() -> Self {
        Self::build_isolated(
            eve_testkit::process_global_ratchet::TwoRepositoryPair::new_empty_isolated(),
            false,
        )
    }

    /// Constructs two independent `TestContext` instances with caller-supplied `SdeRegistry`s and
    /// separate `WorldRepository::with_demo_seed_in_memory_for_sde(...)` databases (`#1583`
    /// SdeRegistry cache & env isolation).
    pub fn with_sdes(
        left_sde: std::sync::Arc<eve_sde::SdeRegistry>,
        right_sde: std::sync::Arc<eve_sde::SdeRegistry>,
    ) -> Self {
        let repos =
            eve_testkit::process_global_ratchet::TwoRepositoryPair::with_demo_seed_with_sdes(
                left_sde,
                right_sde,
            );
        Self::build_isolated(repos, false)
    }

    fn build_isolated(
        repos: eve_testkit::process_global_ratchet::TwoRepositoryPair,
        seed_rng: bool,
    ) -> Self {
        let build_side = |sde: &std::sync::Arc<eve_sde::SdeRegistry>,
                          repo: &std::sync::Arc<eve_db::WorldRepository>| {
            let server = ServerContext::with_sde_and_repository(
                std::sync::Arc::clone(sde),
                std::sync::Arc::clone(repo),
            )
            .with_service_layer_bundle(eve_server_economy::service_layer_bundle())
            .with_service_layer_bundle(eve_server_social::service_layer_bundle());
            let server = if seed_rng {
                server.with_seeded_rng(eve_server::rng::TEST_MODE_DEFAULT_SEED)
            } else {
                server
            };
            let ctx = eve_server::router::TestContext::from_server(server);
            pin_clock(&ctx);
            ctx
        };
        let left = build_side(repos.left_sde(), repos.left_repo());
        let right = build_side(repos.right_sde(), repos.right_repo());
        Self::from_pair(eve_testkit::process_global_ratchet::TwoContextPair::from_parts(
            left, right,
        ))
    }

    fn from_pair(
        pair: eve_testkit::process_global_ratchet::TwoContextPair<eve_server::router::TestContext>,
    ) -> Self {
        assert_ne!(
            pair.left.instance_id, pair.right.instance_id,
            "TwoServerContexts must allocate distinct ServerContext instance_id values"
        );
        assert_ne!(
            pair.left.db.instance_id(),
            pair.right.db.instance_id(),
            "TwoServerContexts must allocate distinct WorldRepository instance_id values"
        );
        Self { pair }
    }

    /// Borrows the left [`eve_server::router::TestContext`].
    pub fn left(&self) -> &eve_server::router::TestContext {
        self.pair.left()
    }

    /// Borrows the right [`eve_server::router::TestContext`].
    pub fn right(&self) -> &eve_server::router::TestContext {
        self.pair.right()
    }

    /// Borrows both `(left, right)` test contexts.
    pub fn both(&self) -> (&eve_server::router::TestContext, &eve_server::router::TestContext) {
        self.pair.both()
    }

    /// Runs [`assert_teardown_invariants`] on both contexts.
    pub fn assert_teardown_invariants(&self) {
        assert_teardown_invariants(self.left());
        assert_teardown_invariants(self.right());
    }
}
