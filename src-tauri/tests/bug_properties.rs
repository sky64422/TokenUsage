use chrono::{Duration as ChronoDuration, Local, TimeZone, Utc};
use proptest::prelude::*;
use std::time::Duration;
use tempfile::TempDir;
use token_usage_lib::{
    application::service::AppCore,
    domain::{
        constants::{clamp_opacity, OpacityPolicy},
        notch::{
            calculate_layout, calculate_layout_target, find_monitor, MonitorArea, NotchDrag,
            NotchEdge, NotchPlacement, Rect, CELL, CELL_HORIZONTAL, MIN_DETAIL_HEIGHT,
        },
        reveal::{folded_rect, NotchReveal, HIDE_GRACE},
        token_usage::{TokenCounts, TokenLedger, TokenUsageStatus},
        types::{AppTheme, PersistedState, ProviderId, SnapshotStatus, WindowKind},
    },
    infrastructure::{
        liquid_capture::{padded_key, FrameCache, FrameKey, MAX_CAPTURE_PADDING},
        notch_window::is_companion_widget_title,
        providers::quota::{agy, grok},
        store::{default_state, load_state, save_state, state_path},
        token_usage::reader::TokenReader,
    },
};

fn edge_strategy() -> impl Strategy<Value = NotchEdge> {
    prop_oneof![
        Just(NotchEdge::Top),
        Just(NotchEdge::Right),
        Just(NotchEdge::Bottom),
        Just(NotchEdge::Left),
    ]
}

fn theme_strategy() -> impl Strategy<Value = AppTheme> {
    prop_oneof![
        Just(AppTheme::Dark),
        Just(AppTheme::Glass),
        Just(AppTheme::Liquid),
    ]
}

fn provider_strategy() -> impl Strategy<Value = ProviderId> {
    prop_oneof![
        Just(ProviderId::Claude),
        Just(ProviderId::Codex),
        Just(ProviderId::Grok),
        Just(ProviderId::Agy),
    ]
}

fn monitor_strategy() -> impl Strategy<Value = MonitorArea> {
    (
        -2560i32..=2560,
        -1080i32..=1080,
        1024u32..=3840,
        768u32..=2160,
        prop_oneof![Just(1.0), Just(1.25), Just(1.5), Just(1.75), Just(2.0)],
        0u32..=64,
    )
        .prop_map(|(x, y, w, h, scale, taskbar)| {
            let bounds = Rect {
                x: f64::from(x),
                y: f64::from(y),
                width: f64::from(w),
                height: f64::from(h),
            };
            let work = Rect {
                x: bounds.x,
                y: bounds.y,
                width: bounds.width,
                height: bounds.height - f64::from(taskbar),
            };
            MonitorArea {
                name: format!("\\\\.\\DISPLAY_{x}_{y}"),
                bounds,
                work,
                scale,
            }
        })
}

proptest! {
    #[test]
    fn prop_agy_epoch_reset_sentinel_sets_resets_at_none(
        remaining in 0u32..=100,
        use_local_epoch in any::<bool>(),
        is_weekly in any::<bool>(),
    ) {
        let reset = if use_local_epoch {
            let local = chrono::DateTime::from_timestamp(0, 0)
                .unwrap()
                .with_timezone(&Local)
                .format("%Y-%m-%d %H:%M")
                .to_string();
            format!("{local} LOC")
        } else {
            "1970-01-01T00:00:00Z".to_string()
        };
        let period = if is_weekly { "Weekly Limit Remaining" } else { "Five Hour Limit Remaining" };
        let report = format!("Quota:\nGemini Models {period} {remaining}% {reset}\n");
        let windows = agy::parse_quota(&report).expect("epoch sentinel must not degrade quota");
        prop_assert_eq!(windows.len(), 1);
        prop_assert_eq!(windows[0].resets_at.as_deref(), None);
        prop_assert_eq!(windows[0].used_percent, Some(100.0 - f64::from(remaining)));
        prop_assert_eq!(windows[0].kind, if is_weekly { WindowKind::Weekly } else { WindowKind::Rolling5h });
    }

    #[test]
    fn prop_agy_absent_reset_time_sets_resets_at_none(
        remaining in 0u32..=100,
        absent in prop_oneof![Just(""), Just("   "), Just("\t"), Just("-"), Just("--"), Just("N/A")],
        is_weekly in any::<bool>(),
    ) {
        let period = if is_weekly { "Weekly Limit Remaining" } else { "Five Hour Limit Remaining" };
        let report = format!("Claude and GPT models\t{period}\t{remaining}%\t{absent}\n");
        let windows = agy::parse_quota(&report).expect("absent reset time must not degrade quota");
        prop_assert_eq!(windows.len(), 1);
        prop_assert_eq!(windows[0].group.as_deref(), Some("Claude"));
        prop_assert_eq!(windows[0].resets_at.as_deref(), None);
        prop_assert_eq!(windows[0].used_percent, Some(100.0 - f64::from(remaining)));
        prop_assert_eq!(windows[0].kind, if is_weekly { WindowKind::Weekly } else { WindowKind::Rolling5h });
    }

    #[test]
    fn prop_agy_claude_gpt_family_is_always_labeled_claude(
        remaining in 0u32..=100,
        variant in prop_oneof![
            Just("Claude and GPT Models"),
            Just("Claude and GPT models"),
            Just("Claude/GPT Models"),
            Just("Claude/GPT models"),
        ],
        ansi_wrap in any::<bool>(),
    ) {
        let raw = format!("Quota:\n{variant} Five Hour Limit Remaining {remaining}% 2026-12-20T12:00:00Z\n");
        let input = if ansi_wrap {
            format!("\x1b[32m{}\x1b[0m", raw.replace('\n', "\r\n"))
        } else {
            raw
        };
        let windows = agy::parse_quota(&input).expect("valid claude/gpt report");
        prop_assert_eq!(windows.len(), 1);
        prop_assert_eq!(windows[0].group.as_deref(), Some("Claude"));
        prop_assert_eq!(windows[0].used_percent, Some(100.0 - f64::from(remaining)));
        prop_assert!(windows[0].resets_at.is_some());
    }

    #[test]
    fn prop_agy_rejects_out_of_range_percentages(
        pct in prop_oneof![101i32..=1000, -1000i32..=-1],
    ) {
        let report = format!("Quota:\nGemini Models Five Hour Limit Remaining {pct}% 2026-12-20T12:00:00Z\n");
        prop_assert!(agy::parse_quota(&report).is_err());
    }

    #[test]
    fn prop_grok_omitted_percent_degrades_without_claiming_zero(
        product_pct in 0u32..=100,
        use_current_period in any::<bool>(),
        unified in any::<bool>(),
    ) {
        let period_json = if use_current_period {
            r#""currentPeriod":{"type":"USAGE_PERIOD_TYPE_WEEKLY","end":"2026-12-20T00:00:00Z"}"#
        } else {
            r#""billingPeriodEnd":"2026-12-20T00:00:00Z""#
        };
        let raw = format!(
            r#"{{"config":{{{period_json},"isUnifiedBillingUser":{unified},"productUsage":[{{"product":"GrokBuild","usagePercent":{product_pct}}}]}}}}"#
        );
        let snap = grok::parse_billing_json(&raw).expect("valid grok json");
        prop_assert_eq!(snap.status, SnapshotStatus::Degraded);
        prop_assert_eq!(snap.primary_used_percent, None);
        prop_assert_eq!(snap.primary_resets_at.as_deref(), Some("2026-12-20T00:00:00Z"));
    }

    #[test]
    fn prop_grok_explicit_percent_ignores_product_usage(
        credit_pct in 0u32..=200,
        product_pct in 0u32..=100,
    ) {
        let raw = format!(
            r#"{{"config":{{"creditUsagePercent":{credit_pct},"currentPeriod":{{"type":"USAGE_PERIOD_TYPE_WEEKLY","end":"2026-12-20T00:00:00Z"}},"productUsage":[{{"product":"GrokBuild","usagePercent":{product_pct}}}]}}}}"#
        );
        let snap = grok::parse_billing_json(&raw).expect("valid grok json");
        prop_assert_eq!(snap.status, SnapshotStatus::Ok);
        prop_assert_eq!(snap.primary_used_percent, Some(f64::from(credit_pct).min(100.0)));
    }

    #[test]
    fn prop_notch_detail_expands_downward_before_shifting_up(
        monitor in monitor_strategy(),
        edge in prop_oneof![Just(NotchEdge::Left), Just(NotchEdge::Right)],
        count in 1usize..=4,
        offset in 0.0f64..=0.6,
        h1 in 80.0f64..=200.0,
        extra in 10.0f64..=200.0,
    ) {
        let placement = NotchPlacement { edge, monitor_hint: Some(monitor.name.clone()), offset };
        let h2 = h1 + extra;
        if let (Ok(l1), Ok(l2)) = (
            calculate_layout(&monitor, &placement, count, true, h1),
            calculate_layout(&monitor, &placement, count, true, h2),
        ) {
            let d1 = l1.detail.unwrap();
            let d2 = l2.detail.unwrap();
            let work_bottom = monitor.work.y + monitor.work.height;
            if d1.y + d2.height <= work_bottom {
                prop_assert!((d2.y - d1.y).abs() < 1e-6, "d1.y={} d2.y={} d2.h={} work_bottom={}", d1.y, d2.y, d2.height, work_bottom);
            }
            prop_assert!(d2.y >= monitor.work.y - 1e-6);
            prop_assert!(d2.y + d2.height <= work_bottom + 1.0);
        }
    }

    #[test]
    fn prop_notch_hover_and_detail_never_move_canvas_or_notch(
        monitor in monitor_strategy(),
        edge in edge_strategy(),
        count in 1usize..=4,
        offset in 0.0f64..=1.0,
        h1 in 48.0f64..=600.0,
        h2 in 48.0f64..=600.0,
        target_ratio in prop::option::of(0.0f64..=1.0),
    ) {
        let placement = NotchPlacement { edge, monitor_hint: Some(monitor.name.clone()), offset };
        if let Ok(collapsed) = calculate_layout(&monitor, &placement, count, false, h1) {
            let notch_logical_len = if collapsed.edge.vertical() {
                collapsed.notch.height / monitor.scale
            } else {
                collapsed.notch.width / monitor.scale
            };
            let target = target_ratio.map(|r| r * notch_logical_len);
            let expanded = calculate_layout_target(&monitor, &placement, count, true, h2, target)
                .expect("expanded layout should succeed when collapsed succeeds");
            prop_assert_eq!(collapsed.notch, expanded.notch);
            prop_assert_eq!(collapsed.window, expanded.window);
            let detail = expanded.detail.expect("expanded must include detail rect");
            prop_assert!(detail.x >= expanded.window.x - 1e-6);
            prop_assert!(detail.y >= expanded.window.y - 1e-6);
            prop_assert!(detail.x + detail.width <= expanded.window.x + expanded.window.width + 1e-6);
            prop_assert!(detail.y + detail.height <= expanded.window.y + expanded.window.height + 1e-6);
            let min_scaled = (MIN_DETAIL_HEIGHT * expanded.metrics.content_scale * monitor.scale).ceil();
            prop_assert!(detail.height <= monitor.work.height + 1e-6);
            prop_assert!(detail.height >= min_scaled.min(monitor.work.height) - 1e-6);
        }
    }

    #[test]
    fn prop_notch_horizontal_cell_width_and_folded_rect_invariants(
        monitor in monitor_strategy(),
        edge in edge_strategy(),
        count in 1usize..=4,
        offset in 0.0f64..=1.0,
    ) {
        let placement = NotchPlacement { edge, monitor_hint: Some(monitor.name.clone()), offset };
        if let Ok(layout) = calculate_layout(&monitor, &placement, count, false, 100.0) {
            let expected_cell = if layout.edge.vertical() { CELL } else { CELL_HORIZONTAL } * layout.metrics.content_scale;
            prop_assert!((layout.metrics.cell - expected_cell).abs() < 1e-9);
            if !layout.edge.vertical() {
                prop_assert!(layout.metrics.cell > CELL * layout.metrics.content_scale);
            }
            let rest = folded_rect(&layout);
            prop_assert!(rest.width > 0.0 && rest.height > 0.0);
            prop_assert!(rest.x >= layout.notch.x - 1e-6);
            prop_assert!(rest.y >= layout.notch.y - 1e-6);
            prop_assert!(rest.x + rest.width <= layout.notch.x + layout.notch.width + 1e-6);
            prop_assert!(rest.y + rest.height <= layout.notch.y + layout.notch.height + 1e-6);
        }
    }

    #[test]
    fn prop_notch_monitor_hint_survives_display_renumbering(
        sec_x in prop_oneof![-2560i32..=-1280, 1920i32..=3840],
        sec_y in -1080i32..=1080,
        renumbered_idx in 2u32..=9,
    ) {
        let primary = MonitorArea {
            name: r"\\.\DISPLAY1".into(),
            bounds: Rect { x: 0., y: 0., width: 1920., height: 1080. },
            work: Rect { x: 0., y: 0., width: 1920., height: 1040. },
            scale: 1.0,
        };
        let secondary = MonitorArea {
            name: format!(r"\\.\DISPLAY{renumbered_idx}"),
            bounds: Rect { x: f64::from(sec_x), y: f64::from(sec_y), width: 2560., height: 1440. },
            work: Rect { x: f64::from(sec_x), y: f64::from(sec_y), width: 2560., height: 1400. },
            scale: 1.25,
        };
        let areas = [primary.clone(), secondary.clone()];
        let coord_hint = format!("{sec_x},{sec_y}");
        let found = find_monitor(&areas, Some(&coord_hint)).expect("coord hint resolves secondary");
        prop_assert_eq!(&found.name, &secondary.name);

        let by_name = find_monitor(&areas, Some(&secondary.name)).expect("exact name resolves");
        prop_assert_eq!(&by_name.name, &secondary.name);

        let main = find_monitor(&areas, Some("main")).expect("main resolves primary");
        prop_assert_eq!(&main.name, &primary.name);
    }

    #[test]
    fn prop_notch_drag_always_produces_valid_placement_and_rejects_nonfinite(
        monitor in monitor_strategy(),
        edge in edge_strategy(),
        count in 1usize..=4,
        points in prop::collection::vec((-4000.0f64..=4000.0, -2000.0f64..=2000.0), 1..=12),
    ) {
        let placement = NotchPlacement { edge, monitor_hint: Some(monitor.name.clone()), offset: 0.5 };
        if let Ok(layout) = calculate_layout(&monitor, &placement, count, false, 100.0) {
            let mut drag = NotchDrag::new(&layout, layout.notch.x + 5.0, layout.notch.y + 5.0, count);
            let monitors = [monitor];
            for (x, y) in points {
                if drag.update(&monitors, x, y).is_ok() {
                    prop_assert!(drag.placement.validate().is_ok());
                }
            }
            prop_assert!(drag.update(&monitors, f64::NAN, 0.0).is_err());
            prop_assert!(drag.update(&monitors, 0.0, f64::INFINITY).is_err());
        }
    }

    #[test]
    fn prop_token_counts_validation_and_overflow_safety(
        input in 0u64..=10_000_000,
        cache_delta in 0u64..=10_000_000,
        output in 0u64..=10_000_000,
        reasoning_delta in 0u64..=10_000_000,
    ) {
        let valid_counts = TokenCounts {
            input: Some(input),
            cache_read: Some(cache_delta.min(input)),
            cache_write: Some(0),
            output: Some(output),
            reasoning: Some(reasoning_delta.min(output)),
        };
        prop_assert!(valid_counts.valid());
        prop_assert_eq!(valid_counts.total(), Some(input + output));

        if cache_delta > 0 {
            let bad_cache = TokenCounts {
                input: Some(input),
                cache_read: Some(input + cache_delta),
                cache_write: None,
                output: Some(output),
                reasoning: None,
            };
            prop_assert!(!bad_cache.valid());
        }
        if reasoning_delta > 0 {
            let bad_reasoning = TokenCounts {
                input: Some(input),
                cache_read: None,
                cache_write: None,
                output: Some(output),
                reasoning: Some(output + reasoning_delta),
            };
            prop_assert!(!bad_reasoning.valid());
        }
    }

    #[test]
    fn prop_token_ledger_preserves_observations_and_expires_old_entries(
        today_inputs in prop::collection::vec((1u64..=50_000, 1u64..=50_000), 1..=10),
        yesterday_inputs in prop::collection::vec((1u64..=50_000, 1u64..=50_000), 0..=6),
    ) {
        let now = Local.with_ymd_and_hms(2026, 12, 6, 12, 0, 0).single().unwrap();
        let yesterday = now - ChronoDuration::days(1);
        let expired = now - ChronoDuration::days(40);
        let mut ledger = TokenLedger::default();

        let mut expected_today_in = 0u64;
        let mut expected_today_out = 0u64;
        for (i, (inp, out)) in today_inputs.iter().enumerate() {
            expected_today_in += inp;
            expected_today_out += out;
            ledger.upsert(
                "owner-a",
                &format!("t:{i}"),
                now - ChronoDuration::minutes(i as i64 + 1),
                Some("gpt-5".into()),
                TokenCounts { input: Some(*inp), cache_read: Some(0), cache_write: None, output: Some(*out), reasoning: Some(0) },
            );
        }

        let mut expected_yest_in = 0u64;
        let mut expected_yest_out = 0u64;
        for (i, (inp, out)) in yesterday_inputs.iter().enumerate() {
            expected_yest_in += inp;
            expected_yest_out += out;
            ledger.upsert(
                "owner-b",
                &format!("y:{i}"),
                yesterday - ChronoDuration::minutes(i as i64 + 1),
                Some("gpt-5".into()),
                TokenCounts { input: Some(*inp), cache_read: Some(0), cache_write: None, output: Some(*out), reasoning: Some(0) },
            );
        }

        ledger.upsert(
            "owner-old",
            "old:0",
            expired,
            Some("gpt-5".into()),
            TokenCounts { input: Some(999_999), cache_read: Some(0), cache_write: None, output: Some(999_999), reasoning: Some(0) },
        );

        let snap = ledger.summarize(now, TokenUsageStatus::Ready, &[]);
        prop_assert_eq!(snap.today.totals.input, Some(expected_today_in));
        prop_assert_eq!(snap.today.totals.output, Some(expected_today_out));
        if yesterday_inputs.is_empty() {
            prop_assert_eq!(snap.yesterday.totals.input, None);
            prop_assert_eq!(snap.yesterday.totals.output, None);
        } else {
            prop_assert_eq!(snap.yesterday.totals.input, Some(expected_yest_in));
            prop_assert_eq!(snap.yesterday.totals.output, Some(expected_yest_out));
        }
        prop_assert_eq!(snap.month.totals.input, Some(expected_today_in + expected_yest_in));
        prop_assert_eq!(snap.month.totals.output, Some(expected_today_out + expected_yest_out));
    }

    #[test]
    fn prop_liquid_frame_cache_hit_returns_empty_and_ignores_alpha(
        width in 1u32..=16,
        height in 1u32..=16,
        x in -2000i32..=2000,
        y in -2000i32..=2000,
        generation in 0u64..=100,
        rgb_seed in any::<u8>(),
        alpha1 in any::<u8>(),
        alpha2 in any::<u8>(),
    ) {
        let key = FrameKey { x, y, width, height, generation };
        let pixels = (width * height) as usize;
        let mut bgra1 = Vec::with_capacity(pixels * 4);
        let mut bgra2 = Vec::with_capacity(pixels * 4);
        for i in 0..pixels {
            let b = rgb_seed.wrapping_add(i as u8);
            let g = rgb_seed.wrapping_mul(3).wrapping_add(i as u8);
            let r = rgb_seed.wrapping_mul(7).wrapping_add(i as u8);
            bgra1.extend_from_slice(&[b, g, r, alpha1]);
            bgra2.extend_from_slice(&[b, g, r, alpha2]);
        }
        let mut cache = FrameCache::default();
        let encoded = cache.frame(key, &bgra1).expect("first frame encodes");
        prop_assert_eq!(encoded.len(), 12 + pixels * 4);
        prop_assert_eq!(&encoded[..4], b"LQ01");
        prop_assert_eq!(&encoded[12..16], &[bgra1[2], bgra1[1], bgra1[0], 255]);

        let cached = cache.frame(key, &bgra2).expect("same RGB with different alpha hits cache");
        prop_assert!(cached.is_empty());
    }

    #[test]
    fn prop_liquid_frame_rejects_invalid_dimensions_and_lengths(
        width in 0u32..=32,
        height in 0u32..=32,
        extra in 1usize..=16,
    ) {
        let mut cache = FrameCache::default();
        let key = FrameKey { x: 0, y: 0, width, height, generation: 1 };
        if width == 0 || height == 0 {
            prop_assert!(cache.frame(key, &[]).is_err());
        } else {
            let wrong_len = (width * height) as usize * 4 + extra;
            prop_assert!(cache.frame(key, &vec![0u8; wrong_len]).is_err());
        }
    }

    #[test]
    fn prop_liquid_padded_key_symmetry_and_max_padding(
        x in -10_000i32..=10_000,
        y in -10_000i32..=10_000,
        width in 1u32..=512,
        height in 1u32..=512,
        padding in 0u32..=MAX_CAPTURE_PADDING + 64,
    ) {
        let key = FrameKey { x, y, width, height, generation: 7 };
        let res = padded_key(key, padding);
        if padding > MAX_CAPTURE_PADDING {
            prop_assert!(res.is_err());
        } else {
            let out = res.expect("valid padding succeeds");
            prop_assert_eq!(out.width, width + padding * 2);
            prop_assert_eq!(out.height, height + padding * 2);
            prop_assert_eq!(out.x, x - padding as i32);
            prop_assert_eq!(out.y, y - padding as i32);
            prop_assert_eq!(out.generation, key.generation);
        }
    }

    #[test]
    fn prop_companion_widget_title_case_insensitive_filter(
        prefix in "[a-zA-Z0-9 _-]{0,12}",
        suffix in "[a-zA-Z0-9 _-]{0,12}",
        keyword in prop_oneof![
            Just("Token Usage"),
            Just("TOKENUSAGE"),
            Just("Economy War Room"),
            Just("economyWarRoom"),
        ],
    ) {
        let title = format!("{prefix}{keyword}{suffix}");
        prop_assert!(is_companion_widget_title(&title));
    }

    #[test]
    fn prop_reveal_grace_period_and_hold_invariants(
        steps in prop::collection::vec((1u64..=400, any::<bool>(), any::<bool>()), 1..=30),
    ) {
        let mut reveal = NotchReveal::default();
        let mut now = Duration::ZERO;
        for (dt_ms, inside, held) in steps {
            now += Duration::from_millis(dt_ms);
            let _ = reveal.update(now, inside, held);
            if inside || held {
                prop_assert!(reveal.shown());
            }
        }
        let after_grace = now + HIDE_GRACE;
        let _ = reveal.update(now + Duration::from_millis(1), false, false);
        let _ = reveal.update(after_grace + Duration::from_millis(1), false, false);
        prop_assert!(!reveal.shown());
    }

    #[test]
    fn prop_opacity_clamp_always_within_policy_bounds(raw in any::<f64>()) {
        let clamped = clamp_opacity(raw);
        if raw.is_finite() {
            prop_assert!((OpacityPolicy::MIN..=OpacityPolicy::MAX).contains(&clamped));
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    #[test]
    fn prop_store_corrupt_json_always_rejects_and_preserves_backup(
        garbage in "[^\\{\\[]*[a-zA-Z0-9!@#$%^&* ]{1,64}",
    ) {
        let dir = TempDir::new().unwrap();
        let path = state_path(dir.path());
        std::fs::write(&path, &garbage).unwrap();
        let res = load_state(dir.path());
        prop_assert!(res.is_err());
        prop_assert!(!path.exists());
        let backup = path.with_file_name("token-usage-state.json.corrupt");
        prop_assert!(backup.exists());
        prop_assert_eq!(std::fs::read_to_string(backup).unwrap(), garbage);
    }

    #[test]
    fn prop_store_roundtrip_clamps_opacity(
        opacity in -5.0f64..=5.0,
        theme in theme_strategy(),
        autostart in any::<bool>(),
        hover_detail in any::<bool>(),
        always_show_notch in any::<bool>(),
        show_orbit in any::<bool>(),
    ) {
        let dir = TempDir::new().unwrap();
        let mut state: PersistedState = default_state();
        state.settings.opacity = opacity;
        state.settings.theme = theme;
        state.settings.autostart = autostart;
        state.settings.hover_detail = hover_detail;
        state.settings.always_show_notch = always_show_notch;
        state.settings.show_orbit = show_orbit;
        save_state(dir.path(), &state).unwrap();
        let loaded = load_state(dir.path()).unwrap();
        prop_assert!((loaded.settings.opacity - clamp_opacity(opacity)).abs() < 1e-12);
        prop_assert_eq!(loaded.settings.theme, theme);
        prop_assert_eq!(loaded.settings.autostart, autostart);
        prop_assert_eq!(loaded.settings.hover_detail, hover_detail);
        prop_assert_eq!(loaded.settings.always_show_notch, always_show_notch);
        prop_assert_eq!(loaded.settings.show_orbit, show_orbit);
    }

    #[test]
    fn prop_settings_persistence_failure_preserves_in_memory_state(
        opacity in 0.35f64..=1.0,
        theme in theme_strategy(),
        provider in provider_strategy(),
        enabled in any::<bool>(),
        autostart in any::<bool>(),
    ) {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir(state_path(dir.path())).unwrap();
        let initial = default_state();
        let core = AppCore::new(initial.clone(), dir.path().to_path_buf());

        prop_assert!(core.set_opacity(opacity).is_err());
        prop_assert_eq!(core.get_state(), initial.clone());
        prop_assert!(core.set_theme(theme).is_err());
        prop_assert_eq!(core.get_state(), initial.clone());
        prop_assert!(core.set_provider_enabled(provider, enabled).is_err());
        prop_assert_eq!(core.get_state(), initial.clone());
        prop_assert!(core.set_autostart(autostart).is_err());
        prop_assert_eq!(core.get_state(), initial);
    }

    #[test]
    fn prop_codex_reader_incremental_deltas_and_reroute_attribution(
        d1_in in 10u64..=5_000,
        d1_out in 10u64..=5_000,
        d2_in in 10u64..=5_000,
        d2_out in 10u64..=5_000,
    ) {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("session.jsonl");
        let now = Local::now();
        let t0 = (now - ChronoDuration::minutes(3)).with_timezone(&Utc).to_rfc3339();
        let t1 = (now - ChronoDuration::minutes(2)).with_timezone(&Utc).to_rfc3339();
        let t2 = (now - ChronoDuration::minutes(1)).with_timezone(&Utc).to_rfc3339();

        let tot1_in = d1_in;
        let tot1_out = d1_out;
        let tot2_in = d1_in + d2_in;
        let tot2_out = d1_out + d2_out;

        let lines = [
            format!(r#"{{"type":"session_meta","timestamp":"{t0}","payload":{{"id":"sess-1"}}}}"#),
            format!(r#"{{"type":"turn_context","timestamp":"{t0}","payload":{{"model":"gpt-5-codex"}}}}"#),
            format!(r#"{{"type":"event_msg","timestamp":"{t1}","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":{tot1_in},"cached_input_tokens":0,"output_tokens":{tot1_out},"reasoning_output_tokens":0,"total_tokens":{}}},"last_token_usage":{{"input_tokens":{d1_in},"cached_input_tokens":0,"output_tokens":{d1_out},"reasoning_output_tokens":0,"total_tokens":{}}}}}}}}}"#, tot1_in + tot1_out, d1_in + d1_out),
            format!(r#"{{"type":"event_msg","timestamp":"{t2}","payload":{{"type":"model_reroute","to_model":"gpt-5.4"}}}}"#),
            format!(r#"{{"type":"event_msg","timestamp":"{t2}","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":{tot2_in},"cached_input_tokens":0,"output_tokens":{tot2_out},"reasoning_output_tokens":0,"total_tokens":{}}},"last_token_usage":{{"input_tokens":{d2_in},"cached_input_tokens":0,"output_tokens":{d2_out},"reasoning_output_tokens":0,"total_tokens":{}}}}}}}}}"#, tot2_in + tot2_out, d2_in + d2_out),
        ];
        std::fs::write(&file, format!("{}\n", lines.join("\n"))).unwrap();

        let mut reader = TokenReader::new(dir.path().to_path_buf());
        reader.scan(now);
        let snap = reader.summary(now, &[]);
        prop_assert_eq!(snap.today.totals.input, Some(d1_in + d2_in));
        prop_assert_eq!(snap.today.totals.output, Some(d1_out + d2_out));

        let codex_row = snap.today.models.iter().find(|m| m.model.as_deref() == Some("gpt-5-codex"));
        let rerouted_row = snap.today.models.iter().find(|m| m.model.as_deref() == Some("gpt-5.4"));
        prop_assert_eq!(codex_row.and_then(|r| r.counts.input), Some(d1_in));
        prop_assert_eq!(rerouted_row.and_then(|r| r.counts.input), Some(d2_in));
    }
}

#[test]
fn implicit_invariants_rust_regressions() {
    use token_usage_lib::domain::notch::calculate_layout_full;
    use token_usage_lib::infrastructure::providers::quota::{codex, snapshot};

    let op = clamp_opacity(f64::NAN);
    assert!(op.is_finite() && (OpacityPolicy::MIN..=OpacityPolicy::MAX).contains(&op));
    let dir = TempDir::new().unwrap();
    let mut bad_state = default_state();
    bad_state.settings.opacity = f64::NAN;
    save_state(dir.path(), &bad_state).unwrap();
    let loaded = load_state(dir.path()).unwrap();
    assert!(loaded.settings.opacity.is_finite());

    let broken_json = r#"{"settings":{"opacity":0.8,"autostart":false,"claude":{"enabled":false},"codex":{"enabled":false},"grok":{"enabled":false},"agy":{"enabled":false},"notch":{"edge":"right","monitor_hint":null,"offset":9.0}}}"#;
    std::fs::write(state_path(dir.path()), broken_json).unwrap();
    let repaired = load_state(dir.path()).unwrap();
    assert!(!repaired.settings.enabled_provider_ids().is_empty());
    assert!(repaired.settings.notch.validate().is_ok());
    assert_eq!(repaired.version, 1);

    let mon = MonitorArea {
        name: "M1".into(),
        bounds: Rect { x: 0., y: 0., width: 1920., height: 1080. },
        work: Rect { x: 0., y: 0., width: 1920., height: 1080. },
        scale: 1.0,
    };
    let top_zero = NotchPlacement { edge: NotchEdge::Top, monitor_hint: Some("M1".into()), offset: 0.0 };
    assert!(calculate_layout_full(&mon, &top_zero, 1, true, 240., Some(f64::NAN), false).is_err());
    let tiny_mon = MonitorArea { scale: 0.001, ..mon.clone() };
    assert!(calculate_layout_full(&tiny_mon, &top_zero, 1, false, 240., None, false).is_err());

    let layout = calculate_layout_full(&mon, &top_zero, 1, true, 240., Some(1000.), true).unwrap();
    let d = layout.detail.unwrap();
    assert!(d.x >= layout.window.x && d.x + d.width <= layout.window.x + layout.window.width);
    let t = layout.toast.unwrap();
    assert!(t.y >= layout.window.y && t.y + t.height <= layout.window.y + layout.window.height);

    let mut hit_layout = layout.clone();
    hit_layout.detail = Some(Rect { x: 1.0, y: 0.0, width: 3e-16, height: 100.0 });
    let _ = hit_layout.hit(1.0, 50.0);

    let mut a = TokenCounts { input: Some(u64::MAX / 2 + 1), output: Some(10), ..Default::default() };
    let b = TokenCounts { input: Some(u64::MAX / 2), output: Some(10), ..Default::default() };
    assert!(!a.add(&b));

    let mut ledger = TokenLedger::default();
    let now = Local::now();
    let cutoff = now.date_naive() - ChronoDuration::days(10);
    ledger.prune(cutoff);
    ledger.upsert("f", "old", now - ChronoDuration::days(40), None, TokenCounts { input: Some(5), output: Some(5), ..Default::default() });
    ledger.prune(cutoff);
    assert_eq!(ledger.summarize(now, TokenUsageStatus::Ready, &[]).month.totals.total(), None);

    ledger.register_lineage("A", "B");
    ledger.register_lineage("B", "A");
    ledger.upsert("f1", "A:1", now, None, TokenCounts { input: Some(10), output: Some(5), ..Default::default() });
    ledger.upsert("f2", "B:1", now, None, TokenCounts { input: Some(10), output: Some(5), ..Default::default() });
    assert_eq!(ledger.summarize(now, TokenUsageStatus::Ready, &[]).today.totals.total(), Some(15));

    let wham = format!(r#"{{"rate_limit":{{"primary_window":{{"used_percent":10,"reset_after_seconds":{}}}}}}}"#, i64::MAX);
    let parsed_codex = codex::parse_wham_usage(&wham).unwrap();
    assert_eq!(parsed_codex.windows[0].resets_at, None);

    let grok_raw = r#"{"config":{"creditUsagePercent":10,"currentPeriod":{"type":"WEEKLY","end":""},"billingPeriodEnd":"2026-08-06T12:00:00Z"}}"#;
    let parsed_grok = grok::parse_billing_json(grok_raw).unwrap();
    assert_eq!(parsed_grok.windows[0].resets_at.as_deref(), Some("2026-08-06T12:00:00Z"));

    let ms_str = snapshot::parse_timestamp_value(&serde_json::json!("1780000000000"), true, false);
    assert!(ms_str.is_some());
    let nan_win = snapshot::percent_window(WindowKind::Weekly, "Week", Some(f64::NAN), None);
    assert!(nan_win.used.is_finite() && nan_win.used_percent.is_none());
}
