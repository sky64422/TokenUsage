use token_usage_lib::application::service::AppCore;
use token_usage_lib::domain::notch::*;
use token_usage_lib::domain::reveal::{REST_DEPTH, REST_LENGTH};
use token_usage_lib::domain::types::{PersistedState, ProviderId};

const ALL_EDGES: [NotchEdge; 4] = [NotchEdge::Right, NotchEdge::Left, NotchEdge::Top, NotchEdge::Bottom];
const SCALES: [f64; 4] = [1., 1.25, 1.5, 2.];

fn monitor(scale: f64) -> MonitorArea {
    MonitorArea {
        name: "test".into(),
        bounds: Rect { x: -1920., y: 0., width: 1920., height: 1080. },
        work: Rect { x: -1920., y: 0., width: 1920., height: 1040. },
        scale,
    }
}
fn drag_monitor(scale: f64) -> MonitorArea {
    let b = Rect { x: 0., y: 0., width: 2560., height: 1440. };
    MonitorArea { name: "main".into(), bounds: b, work: b, scale }
}

#[test]
fn adaptive_scaling_and_resolution_work_area_bounds() {
    let large = drag_monitor(1.);
    let small = MonitorArea { bounds: Rect { x: 0., y: 0., width: 1024., height: 1280. }, work: Rect { x: 0., y: 0., width: 1024., height: 1280. }, ..large.clone() };
    let base = calculate_layout(&large, &NotchPlacement::default(), 3, true, 200.).unwrap();
    let comp = calculate_layout(&small, &NotchPlacement::default(), 3, true, 200.).unwrap();
    let cs = calculate_content_scale(1024.);
    assert_eq!((base.notch.width, comp.notch.width), (DEPTH, (DEPTH * cs).round()));
    assert_eq!(comp.detail.unwrap().width, (DETAIL_WIDTH * cs).ceil());

    for scale in SCALES {
        for (w, h) in [(1280_f64, 720_f64), (1366., 768.), (1920., 1080.), (2560., 1440.), (3440., 1440.), (3840., 2160.), (1024., 1280.)] {
            let expected = calculate_content_scale(w.min(h));
            let b = Rect { x: 0., y: 0., width: w * scale, height: h * scale };
            let m = MonitorArea { name: "main".into(), bounds: b, work: b, scale };
            for edge in ALL_EDGES {
                let p = NotchPlacement { edge, offset: 0.7, monitor_hint: Some(m.name.clone()) };
                let closed = calculate_layout(&m, &p, 3, false, 0.).unwrap();
                let open = calculate_layout(&m, &p, 3, true, 440.).unwrap();
                assert!((closed.metrics.content_scale - expected).abs() < 1e-12);
                assert_eq!((closed.metrics.depth, closed.metrics.rest_depth, closed.metrics.rest_length), (DEPTH * expected, REST_DEPTH * expected, REST_LENGTH * expected));
                assert_eq!((closed.window, closed.notch), (open.window, open.notch));
                let d = open.detail.unwrap();
                assert_eq!(d.width, (DETAIL_WIDTH * expected * scale).ceil());
                assert!(d.x >= m.work.x - 0.5 && d.y >= m.work.y - 0.5 && d.x + d.width <= m.work.x + m.work.width + 0.5 && d.y + d.height <= m.work.y + m.work.height + 0.5);
                assert!(d.x >= open.window.x && d.y >= open.window.y && d.x + d.width <= open.window.x + open.window.width && d.y + d.height <= open.window.y + open.window.height);
            }
        }
    }
}

#[test]
fn edge_anchoring_bottom_taskbar_and_hit_regions() {
    for scale in SCALES {
        for edge in [NotchEdge::Right, NotchEdge::Left, NotchEdge::Top] {
            for offset in [0., 0.5, 1.] {
                let l = calculate_layout(&monitor(scale), &NotchPlacement { edge, offset, monitor_hint: None }, 3, true, 360.).unwrap();
                match edge { NotchEdge::Right => assert_eq!(l.notch.x + l.notch.width, 0.), NotchEdge::Left => assert_eq!(l.notch.x, -1920.), _ => assert_eq!(l.notch.y, 0.) }
                let d = l.detail.unwrap();
                assert!(d.x >= -1920. && d.x + d.width <= 0. && d.y >= 0. && d.y + d.height <= 1040.);
            }
        }
        let l = calculate_layout(&monitor(scale), &NotchPlacement::default(), 3, true, 200.).unwrap();
        let d = l.detail.unwrap();
        assert!(!l.hit(d.x + scale, d.y + scale) && l.hit(d.x + 20. * scale, d.y + 20. * scale));
    }

    let m = monitor(1.);
    let mut bp = NotchPlacement { edge: NotchEdge::Bottom, ..Default::default() };
    let bl = calculate_layout(&m, &bp, 3, true, 360.).unwrap();
    assert_eq!(bl.notch.y + bl.notch.height, m.bounds.y + m.bounds.height);
    assert!(bl.notch.y + bl.notch.height > m.work.y + m.work.height);
    assert!(bl.detail.unwrap().y + bl.detail.unwrap().height <= m.work.y + m.work.height);
    bp.offset = f64::NAN;
    assert!(calculate_layout(&m, &bp, 3, false, 360.).is_err());

    let l = calculate_layout(&m, &NotchPlacement::default(), 3, false, 360.).unwrap();
    assert!(!l.hit(l.notch.x + 1., l.notch.y + 1.) && l.hit(l.notch.x + 36., l.notch.y + l.notch.height / 2.) && !l.hit(l.notch.x - 10., l.notch.y + 100.));

    let mut narrow = m.clone();
    narrow.bounds.width = (DEPTH * MIN_CONTENT_SCALE).round() + GAP;
    narrow.work = narrow.bounds;
    assert!(calculate_layout(&narrow, &NotchPlacement::default(), 1, true, 200.).is_err());

    // Circular S-curve end hit tests + bridges on all four edges
    let mut full = m.clone(); full.work = full.bounds;
    for scale in SCALES {
        for edge in ALL_EDGES {
            let l = calculate_layout(&monitor(scale), &NotchPlacement { edge, ..Default::default() }, 3, false, 360.).unwrap();
            let (sh, ir, n) = (l.metrics.shoulder, l.metrics.inner_radius, l.notch);
            let len = if edge.vertical() { n.height } else { n.width };
            let asc = if edge.vertical() { n.width } else { n.height } / l.metrics.depth;
            let arcs = [
                (sh / 2., l.metrics.depth - sh + (sh * sh - (sh / 2.).powi(2)).sqrt()),
                (sh + ir / 2., ir - (ir * ir - (ir / 2.).powi(2)).sqrt()),
            ];
            for (along, bnd) in arcs {
                for end in [along * scale, len - along * scale] {
                    for (ac, exp) in [(bnd - 0.5, false), (bnd + 0.5, true)] {
                        let (x, y) = match edge {
                            NotchEdge::Right => (n.x + ac * asc, n.y + end),
                            NotchEdge::Left => (n.x + n.width - ac * asc, n.y + end),
                            NotchEdge::Bottom => (n.x + end, n.y + ac * asc),
                            NotchEdge::Top => (n.x + end, n.y + n.height - ac * asc),
                        };
                        assert_eq!(l.hit(x, y), exp);
                    }
                }
            }
        }
    }
    for edge in ALL_EDGES {
        let l = calculate_layout(&full, &NotchPlacement { edge, ..Default::default() }, ProviderId::all().len(), true, 200.).unwrap();
        let (n, d) = (l.notch, l.detail.unwrap());
        let (bx, by) = match edge {
            NotchEdge::Right => (n.x - 4., n.y + n.height / 2.),
            NotchEdge::Left => (n.x + n.width + 4., n.y + n.height / 2.),
            NotchEdge::Top => (n.x + n.width / 2., n.y + n.height + 4.),
            NotchEdge::Bottom => (n.x + n.width / 2., n.y - 4.),
        };
        assert!(l.hit(bx, by) && l.hit(d.x + d.width / 2., d.y + d.height / 2.));
    }
}

#[test]
fn changing_detail_preserves_native_canvas_and_notch_position() {
    for edge in ALL_EDGES {
        for scale in SCALES {
            for offset in [0., 0.5, 1.] {
                for count in 1..=4 {
                    let m = monitor(scale);
                    let p = NotchPlacement { edge, offset, monitor_hint: None };
                    let closed = calculate_layout(&m, &p, count, false, 0.).unwrap();
                    let (cell, inset) = (closed.metrics.cell, closed.metrics.inset);
                    let last = inset + cell * (count as f64 - 0.5);
                    for target in [None, Some(inset + cell / 2.), Some(last)] {
                        for height in [78., 150., 234., 400., DETAIL_HEIGHT, 900., 2400.] {
                            let open = calculate_layout_target(&m, &p, count, true, height, target).unwrap();
                            assert_eq!((closed.window, closed.notch, closed.anchor_x, closed.anchor_y), (open.window, open.notch, open.anchor_x, open.anchor_y));
                            let (d, w) = (open.detail.unwrap(), open.window);
                            assert!(d.x >= w.x && d.y >= w.y && d.x + d.width <= w.x + w.width && d.y + d.height <= w.y + w.height);
                            assert!(!closed.hit(d.x + d.width / 2., d.y + d.height / 2.));
                        }
                    }
                }
            }
        }
    }
    let m = monitor(1.);
    assert_eq!(calculate_layout(&m, &NotchPlacement::default(), 2, true, 78.).unwrap().detail.unwrap().height, 78.);
    assert_eq!(calculate_layout(&m, &NotchPlacement::default(), 1, true, 700.).unwrap().detail.unwrap().height, 700.);

    // Target centering & downward expansion before upward shift
    let rp = NotchPlacement { edge: NotchEdge::Right, offset: 0.9, monitor_hint: None };
    let ys: Vec<_> = [41., 111., 181., 251.].map(|t| calculate_layout_target(&m, &rp, 4, true, 78., Some(t)).unwrap().detail.unwrap().y).into();
    assert!(ys.windows(2).all(|w| w[0] < w[1]));
    let tp = NotchPlacement { edge: NotchEdge::Top, offset: 0.5, monitor_hint: None };
    assert!(calculate_layout_target(&m, &tp, 4, true, 78., Some(41.)).unwrap().detail.unwrap().x
        < calculate_layout_target(&m, &tp, 4, true, 78., Some(251.)).unwrap().detail.unwrap().x);
    for edge in [NotchEdge::Left, NotchEdge::Right] {
        let top_p = NotchPlacement { edge, offset: 0.15, monitor_hint: None };
        let short = calculate_layout_target(&m, &top_p, 4, true, 150., Some(80.)).unwrap();
        let tall = calculate_layout_target(&m, &top_p, 4, true, 600., Some(80.)).unwrap();
        assert_eq!(short.detail.unwrap().y, tall.detail.unwrap().y);
        let bot_p = NotchPlacement { edge, offset: 0.9, monitor_hint: None };
        let s2 = calculate_layout_target(&m, &bot_p, 4, true, 150., Some(296.)).unwrap();
        let t2 = calculate_layout_target(&m, &bot_p, 4, true, 600., Some(296.)).unwrap();
        assert!(t2.detail.unwrap().y < s2.detail.unwrap().y && t2.detail.unwrap().y + t2.detail.unwrap().height == m.work.y + m.work.height);
    }
}

#[test]
fn drag_transitions_monitor_seams_and_grab_ratio() {
    for scale in SCALES {
        let m = drag_monitor(scale);
        let l = calculate_layout(&m, &NotchPlacement::default(), 2, false, 200.).unwrap();
        let (sx, sy) = (l.notch.x + 36. * scale, l.notch.y + l.notch.height / 2.);
        let mut d = NotchDrag::new(&l, sx, sy, 2);
        d.update(std::slice::from_ref(&m), sx - 4. * scale, sy).unwrap();
        assert!(!d.active);
        d.update(std::slice::from_ref(&m), sx - 6. * scale, sy).unwrap();
        assert!(d.active);
        for (x, y, edge) in [(2559., 1., NotchEdge::Right), (2500., 1., NotchEdge::Top), (2559., 1., NotchEdge::Top), (1., 200., NotchEdge::Left), (500., 1439., NotchEdge::Bottom), (2559., 600., NotchEdge::Right), (1200., 600., NotchEdge::Right)] {
            d.update(std::slice::from_ref(&m), x, y).unwrap();
            assert_eq!(d.placement.edge, edge);
        }

        // Fast horizontal seam round-trips
        let mut left = m.clone(); left.name = "left".into(); left.bounds.x = -2560.; left.work.x = -2560.;
        let ll = calculate_layout(&left, &NotchPlacement::default(), 2, false, 200.).unwrap();
        let mut sd = NotchDrag::new(&ll, -36. * scale, 600., 2);
        let mons = [m.clone(), left];
        sd.update(&mons, 40. * scale, 600.).unwrap();
        assert_eq!(sd.placement.monitor_hint.as_deref(), Some("main"));
        for _ in 0..3 {
            sd.update(&mons, -180. * scale, 600.).unwrap();
            assert_eq!((sd.placement.monitor_hint.as_deref(), sd.placement.edge), (Some("left"), NotchEdge::Right));
            sd.update(&mons, 180. * scale, 600.).unwrap();
            assert_eq!((sd.placement.monitor_hint.as_deref(), sd.placement.edge), (Some("main"), NotchEdge::Left));
        }
    }

    // Stacked monitors + grab ratio + zero travel
    let mut m = drag_monitor(1.);
    let mut top = m.clone(); top.name = "top".into(); top.bounds.y = -1440.; top.work.y = -1440.;
    let tl = calculate_layout(&top, &NotchPlacement { edge: NotchEdge::Bottom, ..Default::default() }, 2, false, 200.).unwrap();
    let mut td = NotchDrag::new(&tl, 1000., -36., 2);
    let smons = [m.clone(), top];
    td.update(&smons, 1000., 10.).unwrap(); assert_eq!(td.placement.monitor_hint.as_deref(), Some("top"));
    td.update(&smons, 1000., 180.).unwrap(); assert_eq!(td.placement.monitor_hint.as_deref(), Some("main"));
    td.update(&smons, 1000., -180.).unwrap(); assert_eq!(td.placement.monitor_hint.as_deref(), Some("top"));

    let l1 = calculate_layout(&m, &NotchPlacement::default(), 1, false, 200.).unwrap();
    let mut gd = NotchDrag::new(&l1, 2524., l1.notch.y + l1.notch.height / 4., 1);
    gd.update(std::slice::from_ref(&m), 1000., 1.).unwrap();
    let moved = calculate_layout(&m, &gd.placement, 1, false, 200.).unwrap();
    assert!((moved.notch.x + moved.notch.width / 4. - 1000.).abs() <= 1.);
    let cs = calculate_content_scale(CELL_HORIZONTAL + END_PADDING * 2.);
    m.bounds.width = ((CELL_HORIZONTAL + END_PADDING * 2.) * cs).round(); m.work.width = m.bounds.width;
    gd.update(&[m], 100., 1.).unwrap();
    assert_eq!(gd.placement.offset, 0.);
}

#[test]
fn monitor_hints_settings_migration_and_rollback() {
    let p = MonitorArea { name: r"\\.\DISPLAY1".into(), bounds: Rect { x: 0., y: 0., width: 2560., height: 1440. }, work: Rect { x: 0., y: 0., width: 2560., height: 1400. }, scale: 1. };
    let s = MonitorArea { name: r"\\.\DISPLAY2".into(), bounds: Rect { x: -1024., y: 0., width: 1024., height: 1280. }, work: Rect { x: -1024., y: 0., width: 1024., height: 1280. }, scale: 1. };
    let mons = [p.clone(), s.clone()];
    assert_eq!(find_monitor(&mons, Some(r"\\.\DISPLAY2")).unwrap().name, r"\\.\DISPLAY2");
    assert_eq!(find_monitor(&mons, Some("-1024,0")).unwrap().name, r"\\.\DISPLAY2");
    assert_eq!(find_monitor(&mons, None).unwrap().name, r"\\.\DISPLAY1");
    let renum = [MonitorArea { name: r"\\.\DISPLAY_A".into(), ..p }, MonitorArea { name: r"\\.\DISPLAY_B".into(), ..s }];
    assert_eq!(find_monitor(&renum, Some(r"\\.\DISPLAY2")).unwrap().name, r"\\.\DISPLAY_B");
    assert_eq!(find_monitor(&renum, Some(r"\\.\DISPLAY1")).unwrap().name, r"\\.\DISPLAY_A");

    let mut val = serde_json::to_value(PersistedState::default()).unwrap();
    val["settings"].as_object_mut().unwrap().remove("notch");
    val["settings"]["opacity"] = serde_json::json!(0.65);
    let restored: PersistedState = serde_json::from_value(val).unwrap();
    assert_eq!((restored.settings.notch, restored.settings.opacity), (NotchPlacement::default(), 0.65));

    let tmp = tempfile::tempdir().unwrap();
    let blocked = tmp.path().join("file");
    std::fs::write(&blocked, "x").unwrap();
    let core = AppCore::new(PersistedState::default(), blocked);
    assert!(core.set_notch_placement(NotchPlacement { offset: 0.1, ..Default::default() }).is_err());
    assert_eq!(core.get_state().settings.notch, NotchPlacement::default());
}
