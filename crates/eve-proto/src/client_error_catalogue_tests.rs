use crate::{
    marshal, BridgeRpcError, ClientError, InternalFaultKind, IskCents, ItemQtyError, PyRep,
    RejectionFacts, RpcFault, UserErrorArg, UserErrorKey, UserErrorPresentation,
    V24ClientErrorCatalogue, V24ParamKind, WarpPhaseKind, MACHONETERR_WRAPPEDEXCEPTION,
    UI_LABEL_GATE_CLOSED, UI_LABEL_SHIP_TOO_LARGE,
};

fn assert_wire_user_error_has_params(err: &ClientError, expected_params: &[&str]) {
    let body = err.to_macho_error_body(6);
    let PyRep::Tuple(parts) = body else {
        panic!("expected ErrorResponse tuple, got {body:?}");
    };
    assert_eq!(parts[1], PyRep::Integer(MACHONETERR_WRAPPEDEXCEPTION));
    let PyRep::Tuple(inner) = &parts[2] else {
        panic!("expected inner ErrorResponse tuple");
    };
    let PyRep::Bytes(raw) = &inner[0] else {
        panic!("expected marshaled exception bytes");
    };
    let PyRep::ObjectEx { header, .. } = marshal::decode(raw).expect("decode wrapped exception")
    else {
        panic!("expected ObjectEx exception");
    };
    let PyRep::Tuple(hdr) = *header else {
        panic!("expected ObjectEx header tuple");
    };
    assert_eq!(hdr[0], PyRep::Token("eveexceptions.UserError".into()));
    let PyRep::Tuple(u_args) = &hdr[1] else {
        panic!("expected UserError args");
    };
    let PyRep::Dict(entries) = &u_args[1] else {
        panic!("expected UserError dict");
    };
    for &param_name in expected_params {
        assert!(
            entries.iter().any(|(k, _)| k.as_str() == Some(param_name)),
            "wire UserError {:?} missing param '{param_name}' in {entries:?}",
            u_args[0]
        );
    }
}

#[test]
fn v24_catalogue_covers_all_4233_dialogs_and_all_user_error_keys() {
    let catalogue = V24ClientErrorCatalogue::load_embedded().expect("load embedded V24 catalogue");
    assert_eq!(catalogue.version, 1);
    assert_eq!(catalogue.dialog_count(), 4_233);
    assert_eq!(UserErrorKey::ALL.len(), 227);

    for &key in UserErrorKey::ALL {
        catalogue
            .validate_user_error_key(key)
            .unwrap_or_else(|e| panic!("UserErrorKey::{key:?} failed V24 catalogue check: {e}"));
    }

    let jump_spec = catalogue
        .lookup("NotCloseEnoughToJump")
        .expect("NotCloseEnoughToJump in V24 catalogue");
    assert_eq!(jump_spec.dialog_id, 1329);
    assert_eq!(jump_spec.dialog_type, 3);
    assert_eq!(jump_spec.params.len(), 1);
    assert_eq!(jump_spec.params[0].name, "maxdist");
    assert_eq!(jump_spec.params[0].kind, V24ParamKind::Plain);

    let money_spec = catalogue
        .lookup("NotEnoughMoney")
        .expect("NotEnoughMoney in V24 catalogue");
    assert_eq!(money_spec.dialog_id, 1347);
    assert_eq!(money_spec.dialog_type, 2);
    assert_eq!(
        money_spec
            .params
            .iter()
            .map(|p| (p.name.as_str(), p.kind))
            .collect::<Vec<_>>(),
        vec![
            ("balance", V24ParamKind::Numeric),
            ("amount", V24ParamKind::Numeric),
        ]
    );

    let gate_spec = catalogue
        .lookup("ShipCannotUseStargate")
        .expect("ShipCannotUseStargate in V24 catalogue");
    assert_eq!(gate_spec.dialog_id, 7882);
    assert_eq!(gate_spec.dialog_type, 2);
    assert_eq!(
        gate_spec
            .params
            .iter()
            .map(|p| (p.name.as_str(), p.kind))
            .collect::<Vec<_>>(),
        vec![
            ("shipTypeID", V24ParamKind::Item),
            ("whitelist", V24ParamKind::Plain),
        ]
    );

    let unmacho_spec = catalogue
        .lookup("UnMachoDestination")
        .expect("UnMachoDestination in V24 catalogue");
    assert_eq!(unmacho_spec.dialog_id, 1668);
    assert_eq!(unmacho_spec.dialog_type, 2);
    assert_eq!(
        unmacho_spec
            .params
            .iter()
            .map(|p| (p.name.as_str(), p.kind))
            .collect::<Vec<_>>(),
        vec![("what", V24ParamKind::Plain)]
    );

    let question_spec = catalogue
        .lookup("CustomQuestion")
        .expect("CustomQuestion in V24 catalogue");
    assert_eq!(question_spec.dialog_id, 767);
    assert_eq!(question_spec.dialog_type, 4);
    assert_eq!(
        question_spec
            .params
            .iter()
            .map(|p| (p.name.as_str(), p.kind))
            .collect::<Vec<_>>(),
        vec![
            ("header", V24ParamKind::Plain),
            ("question", V24ParamKind::Plain),
        ]
    );

    let mut checked = 0usize;
    for key in UserErrorKey::ALL
        .iter()
        .copied()
        .filter(|k| !k.default_args().is_empty())
    {
        checked += 1;
        let def = ClientError::User {
            key,
            args: key.default_args(),
        };
        catalogue
            .validate_client_error(&def)
            .unwrap_or_else(|e| panic!("default_args for {key:?} failed V24 validation: {e:?}"));
        let def_msg = ClientError::User {
            key,
            args: key.default_args_with_message("detail"),
        };
        catalogue
            .validate_client_error(&def_msg)
            .unwrap_or_else(|e| {
                panic!("default_args_with_message for {key:?} failed V24 validation: {e:?}")
            });
    }
    assert!(
        checked >= 33,
        "expected >= 33 UserErrorKey variants with non-empty default_args, checked {checked}"
    );
}

#[test]
fn all_typed_client_and_bridge_error_constructors_satisfy_v24_catalogue() {
    let catalogue = V24ClientErrorCatalogue::load_embedded().expect("load embedded V24 catalogue");

    let client_cases: Vec<(&str, ClientError)> = vec![
        ("ClientError::user(ShipInWarp)", ClientError::user(UserErrorKey::ShipInWarp)),
        (
            "ClientError::user_with_args(NotEnoughMoney)",
            ClientError::user_with_args(
                UserErrorKey::NotEnoughMoney,
                [
                    ("balance", UserErrorArg::IskCents(IskCents::from_isk(100))),
                    ("amount", UserErrorArg::IskCents(IskCents::from_isk(500))),
                ],
            ),
        ),
        (
            "ClientError::rejected(DeniedTargetSelf)",
            ClientError::rejected(
                UserErrorKey::DeniedTargetSelf,
                RejectionFacts::InvalidTarget {
                    target_id: Some(501),
                    module_id: None,
                    reason: "self".into(),
                },
            ),
        ),
        (
            "ClientError::rejected_with_args(ModuleFitFailed)",
            ClientError::rejected_with_args(
                UserErrorKey::ModuleFitFailed,
                [
                    ("moduleName", UserErrorArg::Str("Damage Control II".into())),
                    ("reason", UserErrorArg::Str("Already fitted".into())),
                ],
                RejectionFacts::FittingValidationFailed {
                    ship_id: Some(501),
                    item_id: Some(701),
                    module_type_id: Some(2048),
                    reason: "Already fitted".into(),
                },
            ),
        ),
        (
            "ClientError::hold_capacity_error(NotEnoughCargoSpace)",
            ClientError::hold_capacity_error(UserErrorKey::NotEnoughCargoSpace, 80.0, 25.0),
        ),
        (
            "ClientError::hold_capacity_error(NotEnoughDroneBaySpace)",
            ClientError::hold_capacity_error(UserErrorKey::NotEnoughDroneBaySpace, 50.0, 25.0),
        ),
        (
            "ClientError::hold_capacity_error(NotEnoughFighterBaySpace)",
            ClientError::hold_capacity_error(UserErrorKey::NotEnoughFighterBaySpace, 100.0, 20.0),
        ),
        (
            "ClientError::hold_capacity_error(NotEnoughSpecialBaySpace)",
            ClientError::hold_capacity_error(UserErrorKey::NotEnoughSpecialBaySpace, 60.0, 10.0),
        ),
        (
            "ClientError::hold_capacity_error(NotEnoughSpace)",
            ClientError::hold_capacity_error(UserErrorKey::NotEnoughSpace, 40.0, 5.0),
        ),
        (
            "ClientError::not_enough_charge_space",
            ClientError::not_enough_charge_space(10.0, 25.0),
        ),
        (
            "ClientError::no_space_for_that",
            ClientError::no_space_for_that(587, 120.0, 40.0),
        ),
        (
            "ClientError::not_enough_cargo_space_for_unit",
            ClientError::not_enough_cargo_space_for_unit(587, 25.0, 10.0),
        ),
        (
            "ClientError::docking_request_denied",
            ClientError::docking_request_denied(UI_LABEL_SHIP_TOO_LARGE),
        ),
        ("ClientError::no_charges", ClientError::no_charges(2410)),
        (
            "ClientError::target_too_far",
            ClientError::target_too_far("Guristas Scout", 484, 42_500.0),
        ),
        (
            "ClientError::ship_cannot_use_stargate",
            ClientError::ship_cannot_use_stargate(19_720, "Subcapitals"),
        ),
        (
            "ClientError::cant_dock_while_module_active",
            ClientError::cant_dock_while_module_active(2281),
        ),
        (
            "ClientError::cant_jump_while_module_active",
            ClientError::cant_jump_while_module_active(2281),
        ),
        ("ClientError::CustomInfo", ClientError::CustomInfo("Modal notice".into())),
        ("ClientError::CustomNotify", ClientError::CustomNotify("Toast notice".into())),
        (
            "ClientError::SessionMismatch",
            ClientError::SessionMismatch("Bound object expired".into()),
        ),
        (
            "ClientError::Unimplemented",
            ClientError::Unimplemented {
                service: "insuranceSvc".into(),
                method: "InsureShip".into(),
            },
        ),
        ("ClientError::Internal", ClientError::Internal("DB error".into())),
    ];

    for (label, err) in client_cases {
        catalogue
            .validate_client_error(&err)
            .unwrap_or_else(|v| panic!("{label} failed V24 catalogue validation: {v:?}"));
        if let Some((key, _)) = err.as_user_error() {
            if let Some(spec) = catalogue.lookup(key.as_str()) {
                let names: Vec<&str> = spec.params.iter().map(|p| p.name.as_str()).collect();
                assert_wire_user_error_has_params(&err, &names);
            }
        }
    }
    assert_wire_user_error_has_params(&ClientError::CustomInfo("Modal notice".into()), &["info"]);
    assert_wire_user_error_has_params(&ClientError::CustomNotify("Toast notice".into()), &["notify"]);
    assert_wire_user_error_has_params(
        &ClientError::SessionMismatch("Bound object expired".into()),
        &["what"],
    );

    let rpc_cases: Vec<(&str, BridgeRpcError, &str, &str)> = vec![
        (
            "ItemQtyError::Zero::into_rpc_error",
            ItemQtyError::Zero.into_rpc_error("InvalidQuantity"),
            "invbroker",
            "Add",
        ),
        (
            "BridgeRpcError::from_client_error",
            BridgeRpcError::from_client_error(ClientError::user(UserErrorKey::ShipCloaked)),
            "beyonce",
            "CmdWarpToStuff",
        ),
        (
            "BridgeRpcError::from_user_key",
            BridgeRpcError::from_user_key(UserErrorKey::WarpTooShort),
            "beyonce",
            "CmdWarpToStuff",
        ),
        (
            "BridgeRpcError::user_error_with_args",
            BridgeRpcError::user_error_with_args(
                UserErrorKey::NotEnoughMoney,
                [
                    ("balance", UserErrorArg::IskCents(IskCents::from_isk(10))),
                    ("amount", UserErrorArg::IskCents(IskCents::from_isk(250))),
                ],
            ),
            "marketProxy",
            "PlaceBuyOrder",
        ),
        (
            "BridgeRpcError::with_client_error",
            BridgeRpcError::with_client_error(
                "CustomTag",
                "detail",
                ClientError::CustomInfo("detail".into()),
            ),
            "station",
            "Dock",
        ),
        (
            "BridgeRpcError::custom_info",
            BridgeRpcError::custom_info("Modal detail"),
            "station",
            "Dock",
        ),
        (
            "BridgeRpcError::invalid_quantity",
            BridgeRpcError::invalid_quantity("Quantity must be positive"),
            "invbroker",
            "Add",
        ),
        (
            "BridgeRpcError::custom_notify",
            BridgeRpcError::custom_notify("Toast detail"),
            "station",
            "Dock",
        ),
        (
            "BridgeRpcError::hold_capacity_error",
            BridgeRpcError::hold_capacity_error(UserErrorKey::NotEnoughCargoSpace, 80.0, 20.0),
            "invbroker",
            "Add",
        ),
        (
            "BridgeRpcError::not_enough_charge_space",
            BridgeRpcError::not_enough_charge_space(10.0, 25.0),
            "dogmaIM",
            "Activate",
        ),
        (
            "BridgeRpcError::no_space_for_that",
            BridgeRpcError::no_space_for_that(587, 100.0, 20.0),
            "invbroker",
            "Add",
        ),
        (
            "BridgeRpcError::not_enough_cargo_space_for_unit",
            BridgeRpcError::not_enough_cargo_space_for_unit(587, 15.0, 5.0),
            "invbroker",
            "Add",
        ),
        (
            "BridgeRpcError::docking_request_denied",
            BridgeRpcError::docking_request_denied(UI_LABEL_SHIP_TOO_LARGE, "too large"),
            "station",
            "Dock",
        ),
        (
            "BridgeRpcError::ship_cannot_use_stargate",
            BridgeRpcError::ship_cannot_use_stargate(19_720, "Subcapitals", "capital denied"),
            "beyonce",
            "CmdStargateJump",
        ),
        (
            "BridgeRpcError::target_out_of_range",
            BridgeRpcError::target_out_of_range("Pirate", 484, 30_000.0, "too far"),
            "dogmaIM",
            "Activate",
        ),
        (
            "BridgeRpcError::target_too_far",
            BridgeRpcError::target_too_far("Pirate", 484, 30_000.0),
            "dogmaIM",
            "Activate",
        ),
        (
            "BridgeRpcError::no_charges_loaded",
            BridgeRpcError::no_charges_loaded(2410, "out of charges"),
            "dogmaIM",
            "Activate",
        ),
        (
            "BridgeRpcError::no_charges",
            BridgeRpcError::no_charges(2410),
            "dogmaIM",
            "Activate",
        ),
        (
            "BridgeRpcError::custom_info_args",
            BridgeRpcError::custom_info_args(
                "GateClosed",
                "Gate closed",
                UserErrorArg::Label(UI_LABEL_GATE_CLOSED),
            ),
            "beyonce",
            "CmdStargateJump",
        ),
        ("BridgeRpcError::gate_closed", BridgeRpcError::gate_closed(50_001_234), "beyonce", "CmdStargateJump"),
        (
            "BridgeRpcError::not_close_enough_to_jump",
            BridgeRpcError::not_close_enough_to_jump(2_600.0, 16_691.0, 16_591.0, 2_500.0),
            "beyonce",
            "CmdStargateJump",
        ),
        (
            "BridgeRpcError::max_open_orders_reached",
            BridgeRpcError::max_open_orders_reached(5, 5),
            "marketProxy",
            "PlaceBuyOrder",
        ),
        (
            "BridgeRpcError::outside_docking_perimeter",
            BridgeRpcError::outside_docking_perimeter(3_200.0, 2_500.0),
            "station",
            "Dock",
        ),
        (
            "BridgeRpcError::warp_distance_too_short",
            BridgeRpcError::warp_distance_too_short("too short"),
            "beyonce",
            "CmdWarpToStuff",
        ),
        (
            "BridgeRpcError::with_rejection",
            BridgeRpcError::with_rejection(
                "NoAmmoLoaded",
                "empty",
                UserErrorKey::NoCharges,
                [("launcher", UserErrorArg::TypeId(2410))],
                RejectionFacts::NoAmmoLoaded {
                    module_id: Some(901),
                    launcher_type_id: Some(2410),
                    required_charge_group: Some(85),
                },
            ),
            "dogmaIM",
            "Activate",
        ),
        (
            "BridgeRpcError::quantum_core_required_fitting",
            BridgeRpcError::quantum_core_required_fitting(1001, "Jita Keepstar", "missing core"),
            "invbroker",
            "Add",
        ),
        (
            "BridgeRpcError::quantum_core_required_repair",
            BridgeRpcError::quantum_core_required_repair(1001, "Jita Keepstar", "missing core"),
            "station",
            "Dock",
        ),
        (
            "BridgeRpcError::quantum_core_required_service",
            BridgeRpcError::quantum_core_required_service(
                1001,
                "Jita Keepstar",
                "cloning",
                "missing core",
            ),
            "station",
            "Dock",
        ),
        (
            "BridgeRpcError::ship_already_in_warp",
            BridgeRpcError::ship_already_in_warp(
                Some(501),
                "CmdGotoPoint",
                Some("Cruising".into()),
                "in warp",
            ),
            "beyonce",
            "CmdWarpToStuff",
        ),
        (
            "BridgeRpcError::ship_in_warp",
            BridgeRpcError::ship_in_warp(
                Some(501),
                "CmdStargateJump",
                Some("Accelerating".into()),
                "in warp",
            ),
            "beyonce",
            "CmdStargateJump",
        ),
        (
            "BridgeRpcError::ship_already_in_warp_for_phase",
            BridgeRpcError::ship_already_in_warp_for_phase(
                Some(501),
                "CmdGotoPoint",
                WarpPhaseKind::Cruising,
                "in warp",
            ),
            "beyonce",
            "CmdWarpToStuff",
        ),
        (
            "BridgeRpcError::ship_in_warp_for_phase",
            BridgeRpcError::ship_in_warp_for_phase(
                Some(501),
                "CmdWarpToStuff",
                WarpPhaseKind::Decelerating,
                "in warp",
            ),
            "beyonce",
            "CmdWarpToStuff",
        ),
        (
            "BridgeRpcError::ship_in_warp_for_restricted_phase",
            BridgeRpcError::ship_in_warp_for_restricted_phase(
                Some(501),
                "CmdStargateJump",
                WarpPhaseKind::Aligning,
                "aligning",
            ),
            "beyonce",
            "CmdStargateJump",
        ),
        (
            "BridgeRpcError::cant_activate_in_warp_for_phase",
            BridgeRpcError::cant_activate_in_warp_for_phase(
                Some(501),
                "Activate",
                WarpPhaseKind::Accelerating,
                "in warp",
            ),
            "dogmaIM",
            "Activate",
        ),
        (
            "BridgeRpcError::cant_activate_in_warp",
            BridgeRpcError::cant_activate_in_warp(
                Some(501),
                "Activate",
                Some("Cruising".into()),
                "in warp",
            ),
            "dogmaIM",
            "Activate",
        ),
        (
            "BridgeRpcError::no_ammo_loaded(type_id)",
            BridgeRpcError::no_ammo_loaded(Some(901), Some(2410), Some(85), None, "no ammo"),
            "dogmaIM",
            "Activate",
        ),
        (
            "BridgeRpcError::no_ammo_loaded(fallback_name)",
            BridgeRpcError::no_ammo_loaded(Some(901), None, None, Some("Blaster"), "no ammo"),
            "dogmaIM",
            "Activate",
        ),
        (
            "BridgeRpcError::not_enough_capacitor",
            BridgeRpcError::not_enough_capacitor(
                Some(501),
                "Light Neutron Blaster II",
                42.5,
                10.25,
                "low cap",
            ),
            "dogmaIM",
            "Activate",
        ),
        (
            "BridgeRpcError::jump_not_enough_capacitor",
            BridgeRpcError::jump_not_enough_capacitor(Some(501), 320.0, 120.0, "low jump cap"),
            "beyonce",
            "CmdStargateJump",
        ),
        (
            "BridgeRpcError::ship_not_in_space",
            BridgeRpcError::ship_not_in_space(
                501,
                Some(9001),
                Some(30_000_142),
                "Activate",
                "not in space",
            ),
            "dogmaIM",
            "Activate",
        ),
        (
            "BridgeRpcError::fitting_validation_failed",
            BridgeRpcError::fitting_validation_failed(
                Some(501),
                Some(701),
                Some(2048),
                "Damage Control II",
                "Only one allowed",
            ),
            "invbroker",
            "Add",
        ),
        (
            "BridgeRpcError::cannot_fit_stacked_module",
            BridgeRpcError::cannot_fit_stacked_module(Some(501), Some(702), 5, "stacked"),
            "invbroker",
            "Add",
        ),
        (
            "BridgeRpcError::invalid_target",
            BridgeRpcError::invalid_target(
                Some(888),
                Some(901),
                "Stasis Webifier II",
                "wrong system",
                "bad target",
            ),
            "dogmaIM",
            "Activate",
        ),
        (
            "BridgeRpcError::invalid_navigation_target",
            BridgeRpcError::invalid_navigation_target(Some(889), "wrong_system", "wrong system"),
            "beyonce",
            "CmdWarpToStuff",
        ),
        (
            "BridgeRpcError::invalid_target_group",
            BridgeRpcError::invalid_target_group(Some(890), "Frigate", "wrong_group", "bad group"),
            "dogmaIM",
            "Activate",
        ),
        (
            "BridgeRpcError::invalid_target_self",
            BridgeRpcError::invalid_target_self(501, "self_orbit", "cannot target self"),
            "dogmaIM",
            "Activate",
        ),
        (
            "BridgeRpcError::targeting_too_far",
            BridgeRpcError::targeting_too_far(
                Some(501),
                Some(888),
                "Guristas Scout",
                587,
                42_500.0,
                15_000.0,
                "out of range",
            ),
            "dogmaIM",
            "AddTarget",
        ),
        (
            "BridgeRpcError::targeting_failed(UnableToTarget)",
            BridgeRpcError::targeting_failed(
                Some(501),
                Some(888),
                UserErrorKey::UnableToTarget,
                "untargetable",
                "unable to target",
            ),
            "dogmaIM",
            "AddTarget",
        ),
        (
            "BridgeRpcError::inventory_not_accessible",
            BridgeRpcError::inventory_not_accessible(
                Some(703),
                Some(9001),
                Some(60_003_760),
                "acl denied",
            ),
            "invbroker",
            "Add",
        ),
        (
            "BridgeRpcError::must_be_docked_at_start_station",
            BridgeRpcError::must_be_docked_at_start_station(
                Some(4001),
                60_003_760,
                Some(60_008_494),
                "wrong station",
            ),
            "contractProxy",
            "AcceptContract",
        ),
        (
            "BridgeRpcError::structure_not_dockable",
            BridgeRpcError::structure_not_dockable(1001, "Anchoring", "not dockable"),
            "station",
            "Dock",
        ),
        (
            "BridgeRpcError::structure_service_access_denied(docking)",
            BridgeRpcError::structure_service_access_denied(
                1001,
                9001,
                "Jita Citadel",
                "docking",
                "acl_denied",
                "docking denied",
            ),
            "station",
            "Dock",
        ),
        (
            "BridgeRpcError::structure_service_access_denied(market)",
            BridgeRpcError::structure_service_access_denied(
                1001,
                9001,
                "Jita Citadel",
                "market",
                "acl_denied",
                "market denied",
            ),
            "marketProxy",
            "PlaceBuyOrder",
        ),
        (
            "BridgeRpcError::weapons_timer_active(dock)",
            BridgeRpcError::weapons_timer_active(9001, "dock", "weapons", false, "timer active"),
            "station",
            "Dock",
        ),
        (
            "BridgeRpcError::weapons_timer_active(jump)",
            BridgeRpcError::weapons_timer_active(9001, "jump", "weapons", true, "timer active"),
            "beyonce",
            "CmdStargateJump",
        ),
        (
            "BridgeRpcError::cannot_jump_with_weapons_timer",
            BridgeRpcError::cannot_jump_with_weapons_timer(
                9001,
                "stargate_jump",
                "weapons",
                "timer active",
            ),
            "beyonce",
            "CmdStargateJump",
        ),
        (
            "BridgeRpcError::invalid_contract_state(Outstanding)",
            BridgeRpcError::invalid_contract_state(4001, "Outstanding", "Finished", "wrong state"),
            "contractProxy",
            "AcceptContract",
        ),
        (
            "BridgeRpcError::invalid_contract_state(InProgress)",
            BridgeRpcError::invalid_contract_state(4002, "InProgress", "Outstanding", "wrong state"),
            "contractProxy",
            "AcceptContract",
        ),
        (
            "BridgeRpcError::invalid_contract_state(Cancelled)",
            BridgeRpcError::invalid_contract_state(4003, "Outstanding", "Cancelled", "cancelled"),
            "contractProxy",
            "AcceptContract",
        ),
        (
            "BridgeRpcError::invalid_contract_state(HasBids)",
            BridgeRpcError::invalid_contract_state(4004, "NoBids", "HasBids", "has bids"),
            "contractProxy",
            "AcceptContract",
        ),
        (
            "BridgeRpcError::contract_ownership_violation",
            BridgeRpcError::contract_ownership_violation(4005, 9002, Some(9001), "not owner"),
            "contractProxy",
            "AcceptContract",
        ),
        (
            "BridgeRpcError::module_not_found(item)",
            BridgeRpcError::module_not_found(901, Some(501), Some(3170), false, "missing"),
            "dogmaIM",
            "Activate",
        ),
        (
            "BridgeRpcError::module_not_found(charges)",
            BridgeRpcError::module_not_found(901, Some(501), Some(3170), true, "missing"),
            "dogmaIM",
            "Activate",
        ),
        (
            "BridgeRpcError::ownership_or_location_violation",
            BridgeRpcError::ownership_or_location_violation(
                705,
                Some(9002),
                Some(60_003_760),
                Some(9001),
                Some(501),
                "not owner",
            ),
            "invbroker",
            "Add",
        ),
        (
            "BridgeRpcError::insufficient_role",
            BridgeRpcError::insufficient_role(1, 0, "station.Dock", "gm role required"),
            "station",
            "Dock",
        ),
        (
            "BridgeRpcError::insufficient_role_with_code",
            BridgeRpcError::insufficient_role_with_code(
                "GMRoleRequired",
                1,
                0,
                "station.Dock",
                "gm role required",
            ),
            "station",
            "Dock",
        ),
    ];

    for (label, rpc_err, svc, method) in rpc_cases {
        assert!(
            rpc_err.client_error.is_some(),
            "{label} must attach typed client_error"
        );
        let mapped = rpc_err.to_client_error_mapped(svc, method);
        assert!(
            !mapped.used_unmapped_custom_info_fallback,
            "{label} unexpectedly hit CustomInfo fallback"
        );
        catalogue
            .validate_client_error(&mapped.client_error)
            .unwrap_or_else(|v| panic!("{label} failed V24 catalogue validation: {v:?}"));
    }
}

#[test]
fn negative_missing_and_incompatible_params_are_rejected_by_name() {
    let catalogue = V24ClientErrorCatalogue::load_embedded().expect("load embedded V24 catalogue");

    let missing_maxdist = catalogue
        .validate_client_error(&ClientError::user(UserErrorKey::NotCloseEnoughToJump))
        .expect_err("NotCloseEnoughToJump without maxdist must fail");
    assert_eq!(missing_maxdist.len(), 1);
    assert!(missing_maxdist[0].contains("maxdist"), "{missing_maxdist:?}");

    let missing_both_money = catalogue
        .validate_client_error(&ClientError::user(UserErrorKey::NotEnoughMoney))
        .expect_err("NotEnoughMoney without balance/amount must fail");
    assert_eq!(missing_both_money.len(), 2);
    assert!(
        missing_both_money.iter().any(|v| v.contains("balance"))
            && missing_both_money.iter().any(|v| v.contains("amount")),
        "{missing_both_money:?}"
    );

    let missing_amount_only = catalogue
        .validate_client_error(&ClientError::user_with_args(
            UserErrorKey::NotEnoughMoney,
            [("balance", UserErrorArg::IskCents(IskCents::from_isk(100)))],
        ))
        .expect_err("NotEnoughMoney without amount must fail");
    assert_eq!(missing_amount_only.len(), 1);
    assert!(missing_amount_only[0].contains("amount"), "{missing_amount_only:?}");

    let missing_balance_only = catalogue
        .validate_client_error(&ClientError::user_with_args(
            UserErrorKey::NotEnoughMoney,
            [("amount", UserErrorArg::IskCents(IskCents::from_isk(500)))],
        ))
        .expect_err("NotEnoughMoney without balance must fail");
    assert_eq!(missing_balance_only.len(), 1);
    assert!(missing_balance_only[0].contains("balance"), "{missing_balance_only:?}");

    let missing_gate_whitelist = catalogue
        .validate_client_error(&ClientError::user_with_args(
            UserErrorKey::ShipCannotUseStargate,
            [("shipTypeID", UserErrorArg::Int(19_720))],
        ))
        .expect_err("ShipCannotUseStargate without whitelist must fail");
    assert_eq!(missing_gate_whitelist.len(), 1);
    assert!(
        missing_gate_whitelist[0].contains("whitelist"),
        "{missing_gate_whitelist:?}"
    );

    let missing_gate_ship = catalogue
        .validate_client_error(&ClientError::user_with_args(
            UserErrorKey::ShipCannotUseStargate,
            [("whitelist", UserErrorArg::Str("Subcapitals".into()))],
        ))
        .expect_err("ShipCannotUseStargate without shipTypeID must fail");
    assert_eq!(missing_gate_ship.len(), 1);
    assert!(
        missing_gate_ship[0].contains("shipTypeID"),
        "{missing_gate_ship:?}"
    );

    let missing_custom_info = catalogue
        .validate_client_error(&ClientError::user(UserErrorKey::CustomInfo))
        .expect_err("UserErrorKey::CustomInfo without info must fail");
    assert_eq!(missing_custom_info.len(), 1);
    assert!(missing_custom_info[0].contains("info"), "{missing_custom_info:?}");

    // Case sensitivity check
    let wrong_case = catalogue
        .validate_client_error(&ClientError::user_with_args(
            UserErrorKey::NotCloseEnoughToJump,
            [("MaxDist", UserErrorArg::Int(2_500))],
        ))
        .expect_err("case-mismatched MaxDist must fail");
    assert!(wrong_case[0].contains("maxdist"), "{wrong_case:?}");

    // PyRep::None and incompatible wire types must be rejected
    let none_arg = ClientError::User {
        key: UserErrorKey::NotCloseEnoughToJump,
        args: vec![("maxdist".into(), PyRep::None)],
    };
    let none_err = catalogue
        .validate_client_error(&none_arg)
        .expect_err("PyRep::None must be rejected");
    assert!(none_err[0].contains("maxdist"), "{none_err:?}");

    let non_numeric = ClientError::User {
        key: UserErrorKey::NotEnoughMoney,
        args: vec![
            ("balance".into(), UserErrorArg::Str("100".into()).into_pyrep()),
            ("amount".into(), PyRep::Real(f64::NAN)),
        ],
    };
    let num_err = catalogue
        .validate_client_error(&non_numeric)
        .expect_err("string and NaN numeric args must be rejected");
    assert_eq!(num_err.len(), 2);
    assert!(
        num_err.iter().any(|v| v.contains("balance"))
            && num_err.iter().any(|v| v.contains("amount")),
        "{num_err:?}"
    );

    let bad_item = ClientError::User {
        key: UserErrorKey::ShipCannotUseStargate,
        args: vec![
            ("shipTypeID".into(), PyRep::String("Rifter".into())),
            ("whitelist".into(), PyRep::String("Subcapitals".into())),
        ],
    };
    let item_err = catalogue
        .validate_client_error(&bad_item)
        .expect_err("string shipTypeID must be rejected for item param");
    assert_eq!(item_err.len(), 1);
    assert!(item_err[0].contains("shipTypeID"), "{item_err:?}");

    // Duplicate argument keys must be rejected, and effective wire value follows last-write-wins.
    let dup_trailing_none = ClientError::User {
        key: UserErrorKey::NotCloseEnoughToJump,
        args: vec![
            ("maxdist".into(), PyRep::Integer(2_500)),
            ("maxdist".into(), PyRep::None),
        ],
    };
    let dup_none_err = catalogue
        .validate_client_error(&dup_trailing_none)
        .expect_err("duplicate maxdist with trailing None must be rejected");
    assert_eq!(dup_none_err.len(), 2, "{dup_none_err:?}");
    assert!(
        dup_none_err
            .iter()
            .any(|v| v.contains("duplicate parameter 'maxdist'"))
            && dup_none_err
                .iter()
                .any(|v| v.contains("incompatible wire value") && v.contains("PyRep::None")),
        "{dup_none_err:?}"
    );

    let dup_both_valid = ClientError::User {
        key: UserErrorKey::NotCloseEnoughToJump,
        args: vec![
            ("maxdist".into(), PyRep::Integer(2_500)),
            ("maxdist".into(), PyRep::Integer(5_000)),
        ],
    };
    let dup_valid_err = catalogue
        .validate_client_error(&dup_both_valid)
        .expect_err("duplicate valid maxdist entries must still be rejected");
    assert_eq!(dup_valid_err.len(), 1, "{dup_valid_err:?}");
    assert!(
        dup_valid_err[0].contains("duplicate parameter 'maxdist'"),
        "{dup_valid_err:?}"
    );

    let dup_extra_key = ClientError::User {
        key: UserErrorKey::NotCloseEnoughToJump,
        args: vec![
            ("maxdist".into(), PyRep::Integer(2_500)),
            ("extra".into(), PyRep::Integer(1)),
            ("extra".into(), PyRep::Integer(2)),
        ],
    };
    let dup_extra_err = catalogue
        .validate_client_error(&dup_extra_key)
        .expect_err("duplicate extra parameter key must be rejected");
    assert_eq!(dup_extra_err.len(), 1, "{dup_extra_err:?}");
    assert!(
        dup_extra_err[0].contains("duplicate parameter 'extra'"),
        "{dup_extra_err:?}"
    );

    // Typed localization kinds (`Item`, `Character`, `Location`, `NpcOrganization`, `MessageId`)
    // must require bare `PyRep::Integer` IDs and reject formatted tuples.
    let tuple_item = ClientError::User {
        key: UserErrorKey::CantDockWhileModuleActive,
        args: vec![("moduleType".into(), UserErrorArg::TypeId(587).into_pyrep())],
    };
    let tuple_item_err = catalogue
        .validate_client_error(&tuple_item)
        .expect_err("(4, typeID) tuple must be rejected for V24ParamKind::Item");
    assert!(tuple_item_err[0].contains("moduleType"), "{tuple_item_err:?}");

    let tuple_character = ClientError::User {
        key: UserErrorKey::InsureShipFailedSingleContract,
        args: vec![(
            "ownerName".into(),
            PyRep::Tuple(vec![PyRep::Integer(999), PyRep::Integer(123)]),
        )],
    };
    let tuple_char_err = catalogue
        .validate_client_error(&tuple_character)
        .expect_err("untagged (999, 123) tuple must be rejected for V24ParamKind::Character");
    assert!(tuple_char_err[0].contains("ownerName"), "{tuple_char_err:?}");
    catalogue
        .validate_client_error(&ClientError::User {
            key: UserErrorKey::InsureShipFailedSingleContract,
            args: vec![("ownerName".into(), PyRep::Integer(90_000_001))],
        })
        .expect("bare integer charID must satisfy V24ParamKind::Character");

    // Plain/Generic must reject arbitrary tuples/unknown UE tags while accepting valid UE_* tuples.
    for (desc, bad_val) in [
        ("1-tuple None", PyRep::Tuple(vec![PyRep::None])),
        (
            "unknown tag 999",
            PyRep::Tuple(vec![PyRep::Integer(999), PyRep::String("bad".into())]),
        ),
        (
            "UE_TYPEID with string",
            PyRep::Tuple(vec![PyRep::Integer(4), PyRep::String("not_int".into())]),
        ),
        (
            "UE_LOC with integer",
            PyRep::Tuple(vec![PyRep::Integer(101), PyRep::Integer(42)]),
        ),
        ("empty list", PyRep::List(vec![])),
        ("list with None", PyRep::List(vec![PyRep::None])),
        (
            "UE_TYPEIDANDQUANTITY with NaN",
            PyRep::Tuple(vec![
                PyRep::Integer(24),
                PyRep::Integer(587),
                PyRep::Real(f64::NAN),
            ]),
        ),
        (
            "UE_MSGARGS malformed inner pair",
            PyRep::Tuple(vec![PyRep::Integer(22), PyRep::String("not_pair".into())]),
        ),
    ] {
        let err = catalogue
            .validate_client_error(&ClientError::User {
                key: UserErrorKey::CustomInfo,
                args: vec![("info".into(), bad_val)],
            })
            .err()
            .unwrap_or_else(|| panic!("expected rejection for {desc}"));
        assert!(err[0].contains("info"), "{desc}: {err:?}");
    }

    for (desc, key, arg_name, good_val) in [
        (
            "NoCharges UE_TYPEID (4, 587)",
            UserErrorKey::NoCharges,
            "launcher",
            UserErrorArg::TypeId(587).into_pyrep(),
        ),
        (
            "UE_LOC 2-tuple",
            UserErrorKey::CustomInfo,
            "info",
            UserErrorArg::Label(UI_LABEL_GATE_CLOSED).into_pyrep(),
        ),
        (
            "UE_LOC 3-tuple",
            UserErrorKey::CustomInfo,
            "info",
            PyRep::Tuple(vec![
                PyRep::Integer(101),
                PyRep::String(UI_LABEL_GATE_CLOSED.into()),
                PyRep::Dict(vec![(PyRep::String("k".into()), PyRep::Integer(1))]),
            ]),
        ),
        (
            "UE_TYPEIDANDQUANTITY (24, 587, 10)",
            UserErrorKey::CustomInfo,
            "info",
            PyRep::Tuple(vec![
                PyRep::Integer(24),
                PyRep::Integer(587),
                PyRep::Integer(10),
            ]),
        ),
        (
            "UE_LIST (103, [Rifter, Merlin])",
            UserErrorKey::CustomInfo,
            "info",
            PyRep::Tuple(vec![
                PyRep::Integer(103),
                PyRep::List(vec![
                    PyRep::String("Rifter".into()),
                    PyRep::String("Merlin".into()),
                ]),
            ]),
        ),
        (
            "UE_TYPEIDL (29, [587, 588])",
            UserErrorKey::CustomInfo,
            "info",
            PyRep::Tuple(vec![
                PyRep::Integer(29),
                PyRep::Tuple(vec![PyRep::Integer(587), PyRep::Integer(588)]),
            ]),
        ),
        (
            "UE_MSGARGS (22, (label, dict))",
            UserErrorKey::CustomInfo,
            "info",
            PyRep::Tuple(vec![
                PyRep::Integer(22),
                PyRep::Tuple(vec![
                    PyRep::String("UI/Messages/Args".into()),
                    PyRep::Dict(vec![]),
                ]),
            ]),
        ),
        (
            "UE_DGMTYPEFX (13, 587, 10)",
            UserErrorKey::CustomInfo,
            "info",
            PyRep::Tuple(vec![
                PyRep::Integer(13),
                PyRep::Integer(587),
                PyRep::Integer(10),
            ]),
        ),
        (
            "UE_DIST (21, 1500.0)",
            UserErrorKey::CustomInfo,
            "info",
            PyRep::Tuple(vec![PyRep::Integer(21), PyRep::Real(1_500.0)]),
        ),
        (
            "non-empty scalar list",
            UserErrorKey::CustomInfo,
            "info",
            PyRep::List(vec![PyRep::String("alpha".into()), PyRep::Integer(7)]),
        ),
    ] {
        catalogue
            .validate_client_error(&ClientError::User {
                key,
                args: vec![(arg_name.into(), good_val)],
            })
            .unwrap_or_else(|e| panic!("valid UE payload {desc} failed validation: {e:?}"));
    }

    // Synthetic single-entry V24 catalogue checks covering kinds not used by current 124 UserErrorKey variants.
    let synthetic_catalogue_for_kind = |kind_json: &str| {
        let json = format!(
            r#"{{"version":1,"source":"synthetic","dialog_count":1,"dialogs":{{"NotCloseEnoughToJump":{{"dialog_id":1329,"dialog_type":3,"body_id":1,"title_id":2,"params":[{{"name":"maxdist","kind":"{kind_json}"}}]}}}}}}"#
        );
        V24ClientErrorCatalogue::from_json_str(&json).expect("parse synthetic catalogue")
    };

    for kind_json in ["messageid", "location", "npcOrganization"] {
        let cat = synthetic_catalogue_for_kind(kind_json);
        let bad = match kind_json {
            "messageid" => UserErrorArg::Label(UI_LABEL_GATE_CLOSED).into_pyrep(),
            _ => PyRep::Tuple(vec![PyRep::Integer(999), PyRep::Integer(123)]),
        };
        assert!(
            cat.validate_client_error(&ClientError::User {
                key: UserErrorKey::NotCloseEnoughToJump,
                args: vec![("maxdist".into(), bad)],
            })
            .is_err(),
            "{kind_json} must reject formatted/untagged tuple"
        );
        cat.validate_client_error(&ClientError::User {
            key: UserErrorKey::NotCloseEnoughToJump,
            args: vec![("maxdist".into(), PyRep::Integer(30_000_142))],
        })
        .unwrap_or_else(|e| panic!("{kind_json} must accept bare Integer ID: {e:?}"));
    }

    for kind_json in ["datetime", "formattedtime", "timeinterval"] {
        let cat = synthetic_catalogue_for_kind(kind_json);
        assert!(
            cat.validate_client_error(&ClientError::User {
                key: UserErrorKey::NotCloseEnoughToJump,
                args: vec![("maxdist".into(), PyRep::Tuple(vec![PyRep::None]))],
            })
            .is_err(),
            "{kind_json} must reject arbitrary Tuple"
        );
        cat.validate_client_error(&ClientError::User {
            key: UserErrorKey::NotCloseEnoughToJump,
            args: vec![("maxdist".into(), PyRep::Integer(133_000_000))],
        })
        .unwrap_or_else(|e| panic!("{kind_json} must accept Integer: {e:?}"));
    }

    let charlist_cat = synthetic_catalogue_for_kind("characterlist");
    for bad_list in [
        PyRep::List(vec![]),
        PyRep::Tuple(vec![]),
        PyRep::List(vec![PyRep::None]),
        PyRep::List(vec![PyRep::String("9001".into())]),
    ] {
        assert!(
            charlist_cat
                .validate_client_error(&ClientError::User {
                    key: UserErrorKey::NotCloseEnoughToJump,
                    args: vec![("maxdist".into(), bad_list)],
                })
                .is_err(),
            "characterlist must reject empty or non-integer container"
        );
    }
    for good_list in [
        PyRep::Integer(90_001),
        PyRep::List(vec![PyRep::Integer(90_001), PyRep::Integer(90_002)]),
        PyRep::Tuple(vec![PyRep::Integer(90_001)]),
    ] {
        charlist_cat
            .validate_client_error(&ClientError::User {
                key: UserErrorKey::NotCloseEnoughToJump,
                args: vec![("maxdist".into(), good_list)],
            })
            .expect("characterlist must accept Integer or non-empty Integer List/Tuple");
    }

    let generic_cat = synthetic_catalogue_for_kind("generic");
    assert!(
        generic_cat
            .validate_client_error(&ClientError::User {
                key: UserErrorKey::NotCloseEnoughToJump,
                args: vec![(
                    "maxdist".into(),
                    PyRep::Tuple(vec![PyRep::Integer(999), PyRep::String("bad".into())]),
                )],
            })
            .is_err(),
        "generic must reject unknown UE_* tuple"
    );
    generic_cat
        .validate_client_error(&ClientError::User {
            key: UserErrorKey::NotCloseEnoughToJump,
            args: vec![("maxdist".into(), UserErrorArg::Label(UI_LABEL_SHIP_TOO_LARGE).into_pyrep())],
        })
        .expect("generic must accept valid UE_LOC tuple");
}

#[test]
fn rpc_fault_round_trips_convert_without_unmapped_custom_info_fallback() {
    let catalogue = V24ClientErrorCatalogue::load_embedded().expect("load embedded V24 catalogue");

    let client_err = ClientError::ship_cannot_use_stargate(19_720, "Subcapitals");
    let fault_client = RpcFault::client(client_err.clone());
    let rpc_client = BridgeRpcError::from_rpc_fault(fault_client);
    let mapped_client = rpc_client.to_client_error_mapped("beyonce", "CmdStargateJump");
    assert!(!mapped_client.used_unmapped_custom_info_fallback);
    assert_eq!(mapped_client.client_error, client_err);
    catalogue
        .validate_client_error(&mapped_client.client_error)
        .expect("RpcFault::Client must validate against V24 catalogue");

    for &kind in InternalFaultKind::ALL {
        let fault_internal = RpcFault::internal(kind, "state mismatch");
        let rpc_internal = BridgeRpcError::from_rpc_fault(fault_internal);
        let mapped_internal = rpc_internal.to_client_error_mapped("invbroker", "GetInventoryFromId");
        assert!(
            !mapped_internal.used_unmapped_custom_info_fallback,
            "InternalFaultKind::{kind:?} hit unmapped CustomInfo fallback"
        );
        assert_eq!(
            mapped_internal.client_error,
            ClientError::Internal(format!("{}: state mismatch", kind.as_code()))
        );
        assert_eq!(rpc_internal.code, kind.as_code());
    }

    let fault_session = RpcFault::session_mismatch("stale moniker oid=42");
    let rpc_session = BridgeRpcError::from_rpc_fault(fault_session);
    assert_eq!(rpc_session.code, "UnMachoDestination");
    let mapped_session = rpc_session.to_client_error_mapped("ship", "MachoBindObject");
    assert!(!mapped_session.used_unmapped_custom_info_fallback);
    assert_eq!(
        mapped_session.client_error,
        ClientError::SessionMismatch("stale moniker oid=42".into())
    );
    assert_eq!(mapped_session.client_error.presentation(), UserErrorPresentation::Modal);
    catalogue
        .validate_client_error(&mapped_session.client_error)
        .expect("RpcFault::SessionMismatch must satisfy UnMachoDestination {what}");
    assert_wire_user_error_has_params(&mapped_session.client_error, &["what"]);

    let fault_unimpl = RpcFault::unimplemented("insuranceSvc", "InsureShip");
    let rpc_unimpl = BridgeRpcError::from_rpc_fault(fault_unimpl);
    assert_eq!(rpc_unimpl.code, "UnimplementedRPC");
    let mapped_unimpl = rpc_unimpl.to_client_error_mapped("insuranceSvc", "InsureShip");
    assert!(!mapped_unimpl.used_unmapped_custom_info_fallback);
    assert_eq!(
        mapped_unimpl.client_error,
        ClientError::Unimplemented {
            service: "insuranceSvc".into(),
            method: "InsureShip".into(),
        }
    );
}

#[test]
fn rpc_fault_internal_session_and_unimplemented_preserved_on_slash_cmd() {
    for service in ["slash", "publicQaToolsServer"] {
        for &kind in InternalFaultKind::ALL {
            let rpc = BridgeRpcError::from_rpc_fault(RpcFault::internal(kind, "slash fault"));
            let mapped = rpc.to_client_error_mapped(service, "SlashCmd");
            assert!(!mapped.used_unmapped_custom_info_fallback);
            assert_eq!(
                mapped.client_error,
                ClientError::Internal(format!("{}: slash fault", kind.as_code())),
                "{service}.SlashCmd downgraded InternalFaultKind::{kind:?}: {:?}",
                mapped.client_error
            );
        }

        let mapped_session =
            BridgeRpcError::from_rpc_fault(RpcFault::session_mismatch("stale moniker"))
                .to_client_error_mapped(service, "SlashCmd");
        assert!(!mapped_session.used_unmapped_custom_info_fallback);
        assert_eq!(
            mapped_session.client_error,
            ClientError::SessionMismatch("stale moniker".into())
        );

        let mapped_unimpl =
            BridgeRpcError::from_rpc_fault(RpcFault::unimplemented(service, "SlashCmd"))
                .to_client_error_mapped(service, "SlashCmd");
        assert!(!mapped_unimpl.used_unmapped_custom_info_fallback);
        assert_eq!(
            mapped_unimpl.client_error,
            ClientError::Unimplemented {
                service: service.into(),
                method: "SlashCmd".into(),
            }
        );

        // Non-SlashError typed User/Rejected faults continue mapping to SlashError on SlashCmd.
        let slash_denied = BridgeRpcError::insufficient_role(1, 0, "slash.SlashCmd", "GM required")
            .to_client_error_mapped(service, "SlashCmd");
        assert!(
            matches!(
                slash_denied.client_error,
                ClientError::User {
                    key: UserErrorKey::SlashError,
                    ..
                }
            ),
            "expected SlashError for insufficient_role on {service}.SlashCmd, got {:?}",
            slash_denied.client_error
        );
    }
}

#[test]
fn pi_and_industry_user_error_keys_match_v24_catalogue_and_reject_missing_params() {
    let catalogue = V24ClientErrorCatalogue::load_embedded().expect("load embedded V24 catalogue");

    let valid_samples = [
        ClientError::user(UserErrorKey::PinDoesNotExist),
        ClientError::user(UserErrorKey::CannotBuildMultipleCommandPins),
        ClientError::user(UserErrorKey::CannotBuildCommandPinWithoutShip),
        ClientError::user(UserErrorKey::CannotManagePlanetWithoutCommandCenter),
        ClientError::user(UserErrorKey::CannotExportNotEnoughSpace),
        ClientError::user(UserErrorKey::ExpeditedTransferNotEnoughSpace),
        ClientError::user(UserErrorKey::IndustryJobNotFound),
        ClientError::user(UserErrorKey::IndustryJobAccessDenied),
        ClientError::user(UserErrorKey::IndustryFacilityNotFound),
        ClientError::user_with_args(
            UserErrorKey::CannotAddToColonyCPUUsageExceeded,
            [("typeName", UserErrorArg::TypeId(2469))],
        ),
        ClientError::user_with_args(
            UserErrorKey::CannotDeployCommandCenterFromAfar,
            [("planetName", UserErrorArg::Str("Amarr VIII".into()))],
        ),
        ClientError::user_with_args(
            UserErrorKey::CantUpgradeCommandCenterSkillRequired,
            [
                ("skillName", UserErrorArg::Str("Command Center Upgrades".into())),
                ("requestedLevel", UserErrorArg::Str("3".into())),
                ("currentLevel", UserErrorArg::Str("2".into())),
            ],
        ),
        ClientError::user_with_args(
            UserErrorKey::CannotImportExportActionsThrottled,
            [("remainingTime", UserErrorArg::Int(300 * 10_000_000))],
        ),
        ClientError::user_with_args(
            UserErrorKey::CannotExportCommodityNotEnough,
            [
                ("desired", UserErrorArg::Int(100)),
                ("typeName", UserErrorArg::TypeId(2389)),
                ("contained", UserErrorArg::Int(20)),
            ],
        ),
        ClientError::user_with_args(
            UserErrorKey::RouteFailedValidationExpeditedSourceLacksCommodityQty,
            [
                ("qty", UserErrorArg::Int(50)),
                ("typeName", UserErrorArg::TypeId(3645)),
            ],
        ),
        ClientError::user_with_args(
            UserErrorKey::PortStandingCheckFail,
            [("corpName", UserErrorArg::Str("Customs Corp".into()))],
        ),
        ClientError::user_with_args(
            UserErrorKey::PISkillLevelToLowForRemoteSensingDistance,
            [
                ("maxScanDistance", UserErrorArg::Real(3.0)),
                ("systemDistance", UserErrorArg::Real(8.5)),
            ],
        ),
        ClientError::user_with_args(
            UserErrorKey::RamInventionWrongDecryptor,
            [("groupName", UserErrorArg::Str("Mineral".into()))],
        ),
        ClientError::user_with_args(
            UserErrorKey::RamInventionJobFailed,
            [("info", UserErrorArg::Str("Invention roll failed".into()))],
        ),
    ];

    for err in &valid_samples {
        catalogue
            .validate_client_error(err)
            .unwrap_or_else(|e| panic!("PI/industry sample {err:?} failed V24 validation: {e:?}"));
        let mapped = BridgeRpcError::from_rpc_fault(RpcFault::client(err.clone()))
            .to_client_error_mapped("planetMgr", "UserLaunchCommodities");
        assert!(!mapped.used_unmapped_custom_info_fallback);
        assert_eq!(&mapped.client_error, err);
    }

    let bad_missing = ClientError::user(UserErrorKey::CannotExportCommodityNotEnough);
    let missing_errs = catalogue
        .validate_client_error(&bad_missing)
        .expect_err("missing params for CannotExportCommodityNotEnough must fail");
    assert!(
        missing_errs.iter().any(|e| e.contains("desired")),
        "{missing_errs:?}"
    );

    let bad_time = ClientError::user_with_args(
        UserErrorKey::CannotImportExportActionsThrottled,
        [("remainingTime", UserErrorArg::Str("soon".into()))],
    );
    let time_errs = catalogue
        .validate_client_error(&bad_time)
        .expect_err("non-numeric remainingTime must fail TimeInterval validation");
    assert!(
        time_errs.iter().any(|e| e.contains("remainingTime")),
        "{time_errs:?}"
    );
}

#[test]
fn market_user_error_keys_match_v24_catalogue_and_reject_missing_params() {
    let catalogue = V24ClientErrorCatalogue::load_embedded().expect("load embedded V24 catalogue");

    let valid_samples = [
        ClientError::user(UserErrorKey::MarketNotAccessibleInSpace),
        ClientError::user(UserErrorKey::MarketUnavailableToYou),
        ClientError::user_with_args(
            UserErrorKey::MktInvalidMarketType,
            [("item", UserErrorArg::Int(34))],
        ),
        ClientError::user(UserErrorKey::MktInvalidRegion),
        ClientError::user(UserErrorKey::MktNonExistingOrder),
        ClientError::user_with_args(
            UserErrorKey::MktNotEnoughCash,
            [
                ("cashAmount", UserErrorArg::IskCents(IskCents(1_000_00))),
                ("tax", UserErrorArg::IskCents(IskCents(50_00))),
                ("balance", UserErrorArg::IskCents(IskCents(200_00))),
            ],
        ),
        ClientError::user(UserErrorKey::MktNotOwner),
        ClientError::user(UserErrorKey::MktOrderDidNotMatch),
        ClientError::user_with_args(
            UserErrorKey::RepackageBeforeSelling,
            [("item", UserErrorArg::Int(587))],
        ),
        ClientError::user_with_args(
            UserErrorKey::NotEnoughMoney,
            [
                ("balance", UserErrorArg::IskCents(IskCents(100_00))),
                ("amount", UserErrorArg::IskCents(IskCents(500_00))),
            ],
        ),
        ClientError::user_with_args(
            UserErrorKey::MarketExceededOrderCount,
            [
                ("curCnt", UserErrorArg::Int(17)),
                ("maxCnt", UserErrorArg::Int(17)),
            ],
        ),
    ];

    for err in &valid_samples {
        catalogue
            .validate_client_error(err)
            .unwrap_or_else(|e| panic!("market sample {err:?} failed V24 validation: {e:?}"));
        let mapped = BridgeRpcError::from_rpc_fault(RpcFault::client(err.clone()))
            .to_client_error_mapped("marketProxy", "PlaceMultiSellOrder");
        assert!(!mapped.used_unmapped_custom_info_fallback);
        assert_eq!(&mapped.client_error, err);
    }

    let missing_repackage = catalogue
        .validate_client_error(&ClientError::user(UserErrorKey::RepackageBeforeSelling))
        .expect_err("RepackageBeforeSelling without item must fail");
    assert!(
        missing_repackage.iter().any(|e| e.contains("item")),
        "{missing_repackage:?}"
    );

    let missing_cash = catalogue
        .validate_client_error(&ClientError::user(UserErrorKey::MktNotEnoughCash))
        .expect_err("MktNotEnoughCash without params must fail");
    assert!(
        missing_cash.iter().any(|e| e.contains("cashAmount"))
            && missing_cash.iter().any(|e| e.contains("tax"))
            && missing_cash.iter().any(|e| e.contains("balance")),
        "{missing_cash:?}"
    );

    let bad_item_kind = catalogue
        .validate_client_error(&ClientError::user_with_args(
            UserErrorKey::MktInvalidMarketType,
            [("item", UserErrorArg::Str("Tritanium".into()))],
        ))
        .expect_err("non-integer item arg must fail V24ParamKind::Item validation");
    assert!(
        bad_item_kind.iter().any(|e| e.contains("item")),
        "{bad_item_kind:?}"
    );
}

#[test]
fn industry_user_error_keys_match_v24_catalogue_and_reject_missing_params() {
    let catalogue = V24ClientErrorCatalogue::load_embedded().expect("load embedded V24 catalogue");

    let valid_samples = [
        ClientError::user(UserErrorKey::IndustryBlueprintAccessDenied),
        ClientError::user(UserErrorKey::IndustryBlueprintNotFound),
        ClientError::user(UserErrorKey::IndustryFacilityAccessDenied),
        ClientError::user(UserErrorKey::IndustryJobAlreadyCompleted),
        ClientError::user(UserErrorKey::IndustryJobNotReady),
        ClientError::user(UserErrorKey::IndustryJobPaused),
        ClientError::user(UserErrorKey::CantAddStructureLimitedToReactionGroup),
        ClientError::user(UserErrorKey::RamBadEndProductForActivity),
        ClientError::user(UserErrorKey::RamCannotCopyABlueprintCopy),
        ClientError::user(UserErrorKey::RamCannotInventABlueprintOriginal),
        ClientError::user(UserErrorKey::RamCannotResearchABlueprintCopy),
        ClientError::user(UserErrorKey::RamTooManyProductionRuns),
        ClientError::user_with_args(
            UserErrorKey::RamNeedMoreForJob,
            [("item", UserErrorArg::Int(34))],
        ),
        ClientError::user_with_args(
            UserErrorKey::RamNeedSkillForJob,
            [
                ("skillLevel", UserErrorArg::Int(1)),
                ("skillID", UserErrorArg::Int(3380)),
            ],
        ),
        ClientError::user_with_args(
            UserErrorKey::RamProductionTimeExceedsLimits,
            [
                ("productionTime", UserErrorArg::Str("31d".into())),
                ("limit", UserErrorArg::Str("30d".into())),
            ],
        ),
        ClientError::user_with_args(
            UserErrorKey::RamRangeLimitationJumps,
            [
                ("num", UserErrorArg::Int(7)),
                ("maxjumps", UserErrorArg::Int(5)),
            ],
        ),
        ClientError::user_with_args(
            UserErrorKey::RamRangeLimitationJumpsNoSkill,
            [("jumps", UserErrorArg::Int(3))],
        ),
        ClientError::user_with_args(
            UserErrorKey::MaxFactorySlotUsageReached,
            [
                ("current", UserErrorArg::Int(1)),
                ("max", UserErrorArg::Int(1)),
            ],
        ),
        ClientError::user_with_args(
            UserErrorKey::MaxResearchFacilitySlotUsageReached,
            [
                ("current", UserErrorArg::Int(1)),
                ("max", UserErrorArg::Int(1)),
            ],
        ),
    ];

    for err in &valid_samples {
        catalogue
            .validate_client_error(err)
            .unwrap_or_else(|e| panic!("industry sample {err:?} failed V24 validation: {e:?}"));
        let mapped = BridgeRpcError::from_rpc_fault(RpcFault::client(err.clone()))
            .to_client_error_mapped("industryManager", "InstallJob");
        assert!(!mapped.used_unmapped_custom_info_fallback);
        assert_eq!(&mapped.client_error, err);
    }

    let missing_need_more = catalogue
        .validate_client_error(&ClientError::user(UserErrorKey::RamNeedMoreForJob))
        .expect_err("RamNeedMoreForJob without item must fail");
    assert!(
        missing_need_more.iter().any(|e| e.contains("item")),
        "{missing_need_more:?}"
    );

    let missing_need_skill = catalogue
        .validate_client_error(&ClientError::user(UserErrorKey::RamNeedSkillForJob))
        .expect_err("RamNeedSkillForJob without skillLevel/skillID must fail");
    assert!(
        missing_need_skill.iter().any(|e| e.contains("skillLevel"))
            && missing_need_skill.iter().any(|e| e.contains("skillID")),
        "{missing_need_skill:?}"
    );

    let bad_skill_id_kind = catalogue
        .validate_client_error(&ClientError::user_with_args(
            UserErrorKey::RamNeedSkillForJob,
            [
                ("skillLevel", UserErrorArg::Int(1)),
                ("skillID", UserErrorArg::Str("Industry".into())),
            ],
        ))
        .expect_err("non-integer skillID must fail V24ParamKind::Item validation");
    assert!(
        bad_skill_id_kind.iter().any(|e| e.contains("skillID")),
        "{bad_skill_id_kind:?}"
    );
}

#[test]
fn sov_user_error_keys_and_params_validate_against_v24_catalogue() {
    let catalogue = V24ClientErrorCatalogue::load_embedded().expect("load embedded V24 catalogue");

    let valid_samples = [
        ClientError::user_with_args(UserErrorKey::CantAnchor, [("type", UserErrorArg::Int(32_458))]),
        ClientError::user_with_args(
            UserErrorKey::CantAnchorGantryInsufficientRoles,
            [("typeName", UserErrorArg::Str("Orbital Skyhook".into()))],
        ),
        ClientError::user_with_args(
            UserErrorKey::CantAnchorStructureRequiresSovereignty,
            [("typeID", UserErrorArg::Int(32_458))],
        ),
        ClientError::user(UserErrorKey::CantAnchorInfrastructureHubAnotherHubPresent),
        ClientError::user(UserErrorKey::CantAnchorNoInfrastructureHub),
        ClientError::user_with_args(
            UserErrorKey::CantAnchorMissingUpgrade,
            [("needs", UserErrorArg::Str("Cynosural Suppression".into()))],
        ),
        ClientError::user_with_args(
            UserErrorKey::CantAnchorItemNotNearPlanet,
            [
                ("typeName", UserErrorArg::Str("Orbital Skyhook".into())),
                ("anchorDistance", UserErrorArg::Int(500)),
            ],
        ),
        ClientError::user_with_args(
            UserErrorKey::CannotLaunchRequiresAlliance,
            [("deployTypeID", UserErrorArg::Int(32_458))],
        ),
        ClientError::user_with_args(
            UserErrorKey::MercenaryDenDeploymentFailedRequiresNearbySkyhook,
            [
                ("minDistance", UserErrorArg::Real(10_000.0)),
                ("typeID", UserErrorArg::Int(85_230)),
            ],
        ),
        ClientError::user_with_args(
            UserErrorKey::MercenaryDenDeploymentFailedMustBeTemperatePlanet,
            [("typeID", UserErrorArg::Int(85_230))],
        ),
        ClientError::user_with_args(
            UserErrorKey::MercenaryDenDeploymentFailedMaximumDensReached,
            [("typeID", UserErrorArg::Int(85_230))],
        ),
        ClientError::user_with_args(
            UserErrorKey::MercenaryDenDeploymentFailedSkillLimits,
            [
                ("typeID", UserErrorArg::Int(85_230)),
                ("skillTypeID", UserErrorArg::Int(85_233)),
                ("level", UserErrorArg::Int(1)),
            ],
        ),
        ClientError::user_with_args(
            UserErrorKey::MercenaryDenDeploymentFailedSkyhookAlreadyOccupied,
            [("typeID", UserErrorArg::Int(85_230))],
        ),
        ClientError::user(UserErrorKey::MercenaryDenMustBeInShipInSolarsystem),
        ClientError::user(UserErrorKey::MercenaryDenUnknown),
        ClientError::user(UserErrorKey::MercenaryDenExtractionDeniedReinforced),
        ClientError::user_with_args(
            UserErrorKey::MercenaryDenExtractionWithoutShieldHp,
            [
                ("minShieldHpPercent", UserErrorArg::Int(50)),
                ("currentShieldHpPercent", UserErrorArg::Int(20)),
            ],
        ),
        ClientError::user(UserErrorKey::CannotExtractPermissionDenied),
        ClientError::user(UserErrorKey::CannotAccessCorpStructureListLackingRoles),
        ClientError::user(UserErrorKey::CantConfigureCorpStationMgrRoleLacking),
        ClientError::user(UserErrorKey::NotAvailableForNpcCorp),
        ClientError::user(UserErrorKey::GroupNotFound),
        ClientError::user(UserErrorKey::ConContractNotFound),
        ClientError::user_with_args(
            UserErrorKey::SovStructureReinforcedCantPerformOperation,
            [("structure", UserErrorArg::Str("Orbital Skyhook".into()))],
        ),
        ClientError::user_with_args(
            UserErrorKey::DeniedActivateEntosisRequiresAllianceMembership,
            [
                ("moduleTypeID", UserErrorArg::Int(34_593)),
                ("targetTypeID", UserErrorArg::Int(32_458)),
            ],
        ),
        ClientError::user_with_args(
            UserErrorKey::DeniedActivateTargetCurrentlyInvulnerableToEntosis,
            [
                ("moduleTypeID", UserErrorArg::Int(34_593)),
                ("targetTypeID", UserErrorArg::Int(32_458)),
            ],
        ),
        ClientError::user_with_args(
            UserErrorKey::TargetNotWithinRangeGeneric,
            [
                ("targetName", UserErrorArg::Str("Sovereignty Hub".into())),
                ("desiredRange", UserErrorArg::Real(250_000.0)),
            ],
        ),
    ];

    for err in &valid_samples {
        catalogue
            .validate_client_error(err)
            .unwrap_or_else(|e| panic!("sov sample {err:?} failed V24 validation: {e:?}"));
        let mapped = BridgeRpcError::from_rpc_fault(RpcFault::client(err.clone()))
            .to_client_error_mapped("sovMgr", "Anchor");
        assert!(!mapped.used_unmapped_custom_info_fallback);
        assert_eq!(&mapped.client_error, err);
    }

    let missing_skill = catalogue
        .validate_client_error(&ClientError::user(
            UserErrorKey::MercenaryDenDeploymentFailedSkillLimits,
        ))
        .expect_err("MercenaryDenDeploymentFailedSkillLimits without params must fail");
    assert!(
        missing_skill.iter().any(|e| e.contains("typeID"))
            && missing_skill.iter().any(|e| e.contains("skillTypeID"))
            && missing_skill.iter().any(|e| e.contains("level")),
        "{missing_skill:?}"
    );

    let bad_item_kind = catalogue
        .validate_client_error(&ClientError::user_with_args(
            UserErrorKey::CantAnchor,
            [("type", UserErrorArg::Str("Sovereignty Hub".into()))],
        ))
        .expect_err("non-integer type must fail V24ParamKind::Item validation");
    assert!(bad_item_kind.iter().any(|e| e.contains("type")), "{bad_item_kind:?}");
}
