//! Unit tests for jr-core: Python-derived reference vectors (see also `tests/golden.rs`)
//! and ported `reference/mockrunning/tests` cases.

use super::*;

/// Reference outputs for Python `random.Random(seed).random()` and `getrandbits(32)`
/// (captured via `python3 -I`, matching golden fixtures).
mod pyrandom {
    use crate::pyrandom::PyRandom;

    #[test]
    fn int_seed_42_matches_python() {
        let mut rng = PyRandom::new(42);
        let randoms: [f64; 5] = [
            0.6394267984578837,
            0.025010755222666936,
            0.27502931836911926,
            0.22321073814882275,
            0.7364712141640124,
        ];
        for expected in randoms {
            assert_eq!(rng.random(), expected, "seed 42 random()");
        }
        // getrandbits(32) requires a fresh instance because each random() consumes two raw u32 draws.
        let mut raw = PyRandom::new(42);
        let expected: [u32; 5] = [2746317213, 478163327, 107420369, 3184935163, 1181241943];
        for value in expected {
            assert_eq!(raw.genrand_u32(), value, "seed 42 genrand_u32");
        }
        // Verify raw generator state stays bit-exact after 5 random() calls.
        assert_eq!(
            rng.genrand_u32(),
            2906402157,
            "seed 42 genrand_u32 after 5 random()"
        );
    }

    #[test]
    fn int_seed_0_and_int32_max_match_python() {
        let mut zero = PyRandom::new(0);
        assert_eq!(zero.random(), 0.8444218515250481, "seed 0 random()");
        let mut zero_raw = PyRandom::new(0);
        assert_eq!(zero_raw.genrand_u32(), 3626764237, "seed 0 genrand_u32");
        let mut max = PyRandom::new(2147483647);
        assert_eq!(max.random(), 0.3177580158172969, "seed 2^31-1 random()");
        let mut max_raw = PyRandom::new(2147483647);
        assert_eq!(max_raw.genrand_u32(), 1364760256, "seed 2^31-1 genrand_u32");
    }

    #[test]
    fn str_seed_matches_python() {
        let mut rng = PyRandom::from_str_seed("lateral:42");
        let expected: [f64; 5] = [
            0.3962920750562158,
            0.7238973026927359,
            0.8956330420201226,
            0.07346062294611722,
            0.9812375782733236,
        ];
        for value in expected {
            assert_eq!(rng.random(), value, "lateral:42 random()");
        }
        let mut other = PyRandom::from_str_seed("lateral:2147483647");
        assert_eq!(
            other.random(),
            0.1460267757413759,
            "lateral:2^31-1 random()"
        );
    }

    #[test]
    fn random_stays_in_unit_interval() {
        let mut rng = PyRandom::new(12345);
        for _ in 0..1000 {
            let value = rng.random();
            assert!(
                (0.0..1.0).contains(&value),
                "random() out of [0,1): {value}"
            );
        }
    }
}

/// Math boundary cases (expected values captured from `reference/gpx.py` via `python3 -I`).
mod math {
    use super::*;

    const ROUTE_A: [Point; 2] = [
        Point {
            latitude: 31.2304,
            longitude: 121.4737,
        },
        Point {
            latitude: 31.2308,
            longitude: 121.4742,
        },
    ];

    #[test]
    fn distance_zero_for_identical_points() {
        assert_eq!(distance_meters(ROUTE_A[0], ROUTE_A[0]), 0.0);
    }

    #[test]
    fn distance_known_values_match_python() {
        // 1 deg longitude at the equator ~= 111194.92664455874 m (Python distance_meters).
        assert_eq!(
            distance_meters(Point::new(0.0, 0.0), Point::new(0.0, 1.0)),
            111_194.926_644_558_74
        );
        assert_eq!(
            distance_meters(ROUTE_A[0], ROUTE_A[1]),
            65.103_053_005_741_6
        );
    }

    #[test]
    fn distance_clamps_haversine_at_antipode() {
        // sin^2(pi/2) = 1 -> asin(min(1, 1)) = pi/2 -> pi * R (exercises gpx.py:26 clamp).
        assert_eq!(
            distance_meters(Point::new(0.0, 0.0), Point::new(0.0, 180.0)),
            20_015_086.796_020_57
        );
    }

    #[test]
    fn interpolate_clamps_fraction() {
        let (a, b) = (Point::new(0.0, 0.0), Point::new(1.0, 1.0));
        assert_eq!(interpolate(a, b, -0.5), a, "fraction < 0 钳到 0");
        assert_eq!(interpolate(a, b, 2.0), b, "fraction > 1 钳到 1");
        assert_eq!(interpolate(a, b, 0.25), Point::new(0.25, 0.25));
        // Python min(1.0, NaN) == 1.0 -> NaN fraction resolves to b (reference parity).
        assert_eq!(interpolate(a, b, f64::NAN), b);
    }

    #[test]
    fn offset_point_known_values_match_python() {
        let north_degree = 111_194.926_644_558_74; // 1 deg latitude arc length.
        let moved = offset_point(Point::new(0.0, 0.0), north_degree, 50.0);
        assert_eq!(moved.latitude, 1.0);
        assert_eq!(moved.longitude, 0.000_449_660_802_959_365_3);
        // cos(89.9 deg) < 0.01 -> lon_scale clamps to floor 0.01 (gpx.py:40).
        let polar = offset_point(Point::new(89.9, 0.0), 1000.0, 1000.0);
        assert_eq!(polar.latitude, 89.908_993_216_059_19);
        assert_eq!(polar.longitude, 0.899_321_605_918_730_6);
        let shanghai = offset_point(Point::new(31.2304, 121.4737), -30.0, 10.0);
        assert_eq!(shanghai.latitude, 31.230_130_203_518_225);
        assert_eq!(shanghai.longitude, 121.473_805_172_830_68);
    }

    #[test]
    fn bearing_cardinal_directions_match_python() {
        let origin = Point::new(0.0, 0.0);
        assert_eq!(bearing_radians(origin, Point::new(1.0, 0.0)), 0.0, "北");
        assert_eq!(
            bearing_radians(origin, Point::new(0.0, 1.0)),
            std::f64::consts::FRAC_PI_2,
            "东"
        );
        assert_eq!(
            bearing_radians(origin, Point::new(0.0, -1.0)),
            -std::f64::consts::FRAC_PI_2,
            "西"
        );
        assert_eq!(
            bearing_radians(origin, Point::new(-1.0, 0.0)),
            std::f64::consts::PI,
            "南"
        );
        assert_eq!(
            bearing_radians(Point::new(1.0, 2.0), Point::new(1.0, 2.0)),
            0.0,
            "同点 atan2(0,0)"
        );
    }
}

/// `route_points` validation error branches (`motion.py:8-19`).
mod routes {
    use super::*;

    const ROUTE_A: [Point; 2] = [
        Point {
            latitude: 31.2304,
            longitude: 121.4737,
        },
        Point {
            latitude: 31.2308,
            longitude: 121.4742,
        },
    ];

    #[test]
    fn node_count_bounds() {
        assert_eq!(route_points(&[]), Err(RouteError::NodeCount));
        assert_eq!(route_points(&ROUTE_A[..1]), Err(RouteError::NodeCount));
        let too_many = vec![ROUTE_A[0]; 10001];
        assert_eq!(route_points(&too_many), Err(RouteError::NodeCount));
        assert_eq!(route_points(&ROUTE_A).map(|p| p.len()), Ok(2));
    }

    #[test]
    fn zero_length_route_rejected() {
        assert_eq!(
            route_points(&[ROUTE_A[0], ROUTE_A[0]]),
            Err(RouteError::ZeroLength)
        );
    }

    #[test]
    fn coordinate_range_branches() {
        let north = Point::new(91.0, 0.0);
        let nan = Point::new(f64::NAN, 0.0);
        let inf = Point::new(f64::INFINITY, 0.0);
        let lng_hi = Point::new(0.0, 180.1);
        let lng_lo = Point::new(0.0, -180.1);
        let lat_hi = Point::new(85.1, 0.0);
        for bad in [north, nan, inf, lng_hi, lng_lo, lat_hi] {
            assert_eq!(
                route_points(&[bad, ROUTE_A[1]]),
                Err(RouteError::CoordinateRange),
                "point {bad:?}"
            );
        }
        // Boundary coordinates (+/-85 lat, +/-180 lon) are inclusive.
        let edges = [Point::new(-85.0, -180.0), Point::new(85.0, 180.0)];
        assert!(route_points(&edges).is_ok());
    }

    #[test]
    fn total_length_threshold_is_inclusive() {
        // Exactly 0.1 m along the equator: 0.1 / 111194.92664455874 deg longitude.
        let span = 0.1 / 111_194.926_644_558_74;
        let route = [Point::new(0.0, 0.0), Point::new(0.0, span)];
        assert!(route_points(&route).is_ok(), "总长 ≥ 0.1 m 应通过");
    }
}

/// `Settings` validation and JSON parsing (`motion.py:22-49`).
mod settings {
    use super::*;

    #[test]
    fn defaults_match_reference() {
        let settings = Settings::default();
        assert_eq!(settings.speed_kmh, 5.0);
        assert_eq!(settings.interval, 1.0);
        assert_eq!(settings.speed_variation_pct, 10.0);
        assert_eq!(settings.lateral_variation_m, 1.0);
        assert_eq!(settings.variation_period, 12.0);
        assert!(!settings.loop_);
        assert_eq!(settings.random_seed, 42);
    }

    #[test]
    fn validate_boundaries_pass() {
        let low = Settings {
            speed_kmh: 0.1,
            interval: 0.1,
            speed_variation_pct: 0.0,
            lateral_variation_m: 0.0,
            variation_period: 2.0,
            loop_: false,
            random_seed: 0,
        };
        let high = Settings {
            speed_kmh: 300.0,
            interval: 10.0,
            speed_variation_pct: 80.0,
            lateral_variation_m: 20.0,
            variation_period: 120.0,
            loop_: true,
            random_seed: 2147483647,
        };
        assert_eq!(low.validate(), Ok(()));
        assert_eq!(high.validate(), Ok(()));
    }

    #[test]
    fn validate_rejects_out_of_range_and_non_finite() {
        // (field, value, expected) — messages match motion.py:42 f"{key} must be within {low}..{high}".
        let cases: [(&str, f64, &str); 9] = [
            ("speed_kmh", 0.09, "speed_kmh must be within 0.1..300"),
            ("speed_kmh", 300.1, "speed_kmh must be within 0.1..300"),
            ("interval", 10.1, "interval must be within 0.1..10"),
            (
                "speed_variation_pct",
                80.1,
                "speed_variation_pct must be within 0..80",
            ),
            (
                "lateral_variation_m",
                20.1,
                "lateral_variation_m must be within 0..20",
            ),
            (
                "variation_period",
                1.9,
                "variation_period must be within 2..120",
            ),
            (
                "variation_period",
                120.1,
                "variation_period must be within 2..120",
            ),
            ("interval", f64::NAN, "interval must be within 0.1..10"),
            (
                "speed_kmh",
                f64::INFINITY,
                "speed_kmh must be within 0.1..300",
            ),
        ];
        for (field, value, message) in cases {
            let mut settings = Settings::default();
            match field {
                "speed_kmh" => settings.speed_kmh = value,
                "interval" => settings.interval = value,
                "speed_variation_pct" => settings.speed_variation_pct = value,
                "lateral_variation_m" => settings.lateral_variation_m = value,
                _ => settings.variation_period = value,
            }
            let error = settings.validate().unwrap_err();
            assert_eq!(error.to_string(), message, "field {field} = {value}");
        }
    }

    #[test]
    fn validate_seed_range() {
        let negative = Settings {
            random_seed: -1,
            ..Settings::default()
        };
        assert_eq!(negative.validate(), Err(SettingsError::SeedNotInt));
        let overflow = Settings {
            random_seed: 2147483648,
            ..Settings::default()
        };
        assert_eq!(overflow.validate(), Err(SettingsError::SeedNotInt));
    }

    #[test]
    fn parse_merges_over_defaults() {
        let partial = Settings::parse(&serde_json::json!({"speed_kmh": 8})).unwrap();
        assert_eq!(partial.speed_kmh, 8.0);
        assert_eq!(partial.interval, 1.0, "缺省字段回落默认值");
        assert_eq!(partial.random_seed, 42);
        let full = Settings::parse(&serde_json::json!({
            "speed_kmh": 300, "interval": 10, "speed_variation_pct": 80,
            "lateral_variation_m": 20, "variation_period": 120,
            "loop": true, "random_seed": 2147483647
        }))
        .unwrap();
        assert_eq!(full.speed_kmh, 300.0);
        assert!(full.loop_);
        assert_eq!(full.random_seed, 2147483647);
        assert_eq!(
            Settings::parse(&serde_json::json!({})),
            Ok(Settings::default())
        );
    }

    #[test]
    fn parse_error_branches_match_reference() {
        let object = serde_json::json!({"extra": 1});
        assert_eq!(Settings::parse(&object), Err(SettingsError::UnknownField));
        let array = serde_json::json!([1, 2]);
        assert_eq!(Settings::parse(&array), Err(SettingsError::UnknownField));
        let loop_string = serde_json::json!({"loop": "false"});
        assert_eq!(
            Settings::parse(&loop_string),
            Err(SettingsError::LoopNotBool)
        );
        let loop_int = serde_json::json!({"loop": 1});
        assert_eq!(Settings::parse(&loop_int), Err(SettingsError::LoopNotBool));
        let seed_float = serde_json::json!({"random_seed": 1.2});
        assert_eq!(Settings::parse(&seed_float), Err(SettingsError::SeedNotInt));
        let seed_bool = serde_json::json!({"random_seed": true});
        assert_eq!(Settings::parse(&seed_bool), Err(SettingsError::SeedNotInt));
        let seed_string = serde_json::json!({"random_seed": "42"});
        assert_eq!(
            Settings::parse(&seed_string),
            Err(SettingsError::SeedNotInt)
        );
        // Mirrors Python float("fast") ValueError text (motion.py:40).
        let bad_string = serde_json::json!({"interval": "fast"});
        assert_eq!(
            Settings::parse(&bad_string),
            Err(SettingsError::Invalid(
                "could not convert string to float: 'fast'".into()
            ))
        );
        // Non-string/non-number values mirror Python TypeError (bool rejection is intentional; see PORTING.md).
        let bool_field = serde_json::json!({"interval": true});
        assert_eq!(
            Settings::parse(&bool_field),
            Err(SettingsError::Invalid(
                "float() argument must be a string or a real number, not 'bool'".into()
            ))
        );
        // Numeric strings are accepted with surrounding whitespace trimmed (Python float() semantics).
        let numeric_string = serde_json::json!({"speed_kmh": " 5.5 "});
        assert_eq!(Settings::parse(&numeric_string).unwrap().speed_kmh, 5.5);
    }

    #[test]
    fn parse_check_order_matches_reference() {
        // motion.py:37-48 checks numeric fields before loop/seed; speed_kmh out-of-range wins.
        let both = serde_json::json!({"loop": "x", "speed_kmh": 999});
        assert_eq!(
            Settings::parse(&both),
            Err(SettingsError::Invalid(
                "speed_kmh must be within 0.1..300".into()
            ))
        );
    }

    #[test]
    fn serialize_uses_loop_rename() {
        let settings = Settings {
            loop_: true,
            ..Settings::default()
        };
        let json = serde_json::to_string(&settings).unwrap();
        assert!(json.contains("\"loop\":true"), "renamed key: {json}");
        assert!(!json.contains("loop_"), "no rust field name leaks: {json}");
    }
}

/// Assertions ported 1:1 from `reference/mockrunning/tests/test_motion.py` and `test_gpx.py`.
/// Each test doc comment cites its source case.
mod ported {
    use super::*;
    use crate::gpx::{GpxError, parse_gpx};

    /// Mirrors `ROUTE` in `test_motion.py:7`.
    const ROUTE_A: [Point; 2] = [
        Point {
            latitude: 31.2304,
            longitude: 121.4737,
        },
        Point {
            latitude: 31.2308,
            longitude: 121.4742,
        },
    ];

    /// Ported from `test_motion.py:9-11` `test_invalid_settings` (NaN covered via `validate`).
    #[test]
    fn test_invalid_settings() {
        let cases: [serde_json::Value; 6] = [
            serde_json::json!({"speed_kmh": 0}),
            serde_json::json!({"lateral_variation_m": -1}),
            serde_json::json!({"speed_variation_pct": 81}),
            serde_json::json!({"loop": "false"}),
            serde_json::json!({"random_seed": 1.2}),
            serde_json::json!({"extra": 1}),
        ];
        for data in &cases {
            assert!(Settings::parse(data).is_err(), "input {data}");
        }
        // {"interval": float('nan')} cannot be expressed in JSON; exercise via validate().
        let nan = Settings {
            interval: f64::NAN,
            ..Settings::default()
        };
        assert!(nan.validate().is_err());
    }

    /// Ported from `test_motion.py:13-15` `test_invalid_routes`.
    #[test]
    fn test_invalid_routes() {
        let cases: [&[Point]; 5] = [
            &[],
            &ROUTE_A[..1],
            &[ROUTE_A[0], ROUTE_A[0]],
            &[Point::new(f64::NAN, 0.0), ROUTE_A[1]],
            &[Point::new(91.0, 0.0), ROUTE_A[1]],
        ];
        for points in cases {
            assert!(route_points(points).is_err(), "points {points:?}");
        }
    }

    /// Ported from `test_motion.py:17-25` `test_motion_repeatability_and_bounds`.
    #[test]
    fn test_motion_repeatability_and_bounds() {
        let settings = Settings::default();
        let points = route_points(&ROUTE_A).unwrap();
        let (mut a, mut b) = (
            Motion::new(&points, &settings),
            Motion::new(&points, &settings),
        );
        for _ in 0..10 {
            let result = a.advance(0.5, &settings);
            assert_eq!(result, b.advance(0.5, &settings), "两次推进必须逐位一致");
            assert!(
                (4.5..=5.5).contains(&result.speed_kmh),
                "speed {}",
                result.speed_kmh
            );
        }
        assert_eq!(a.elapsed(), 5.0);
    }

    /// Ported from `test_motion.py:27-35` `test_end_and_loop`.
    #[test]
    fn test_end_and_loop() {
        let points = route_points(&ROUTE_A).unwrap();
        let settings = Settings {
            speed_variation_pct: 0.0,
            lateral_variation_m: 0.0,
            ..Settings::default()
        };
        let mut motion = Motion::new(&points, &settings);
        let result = motion.advance(1000.0, &settings);
        assert!(result.done && distance_meters(result.point, *points.last().unwrap()) < 0.001);
        // With loop=true, done stays false and laps increment (Python: Settings(loop=True)).
        let loop_settings = Settings {
            loop_: true,
            ..Settings::default()
        };
        let mut looping = Motion::new(&points, &settings);
        assert!(!looping.advance(1000.0, &loop_settings).done);
        assert!(looping.laps() > 0);
    }

    /// Ported from `test_motion.py:37-58` `test_long_straight_lateral_motion_is_bounded_and_not_periodic`.
    #[test]
    fn test_long_straight_lateral_motion_is_bounded_and_not_periodic() {
        let points = [Point::new(0.0, 0.0), Point::new(0.0, 0.02)];

        #[allow(clippy::type_complexity)]
        let sample = |settings: &Settings| -> (Vec<f64>, Vec<f64>) {
            let mut motion = Motion::new(&points, settings);
            let mut offsets = Vec::new();
            let mut normalized = Vec::new();
            for _ in 0..96 {
                let result = motion.advance(1.0, settings);
                assert!(!result.done);
                let meters = distance_meters(result.point, Point::new(0.0, result.point.longitude));
                offsets.push(meters.copysign(result.point.latitude));
                normalized.push(
                    offsets.last().unwrap()
                        / (std::f64::consts::PI * motion.distance() / motion.total()).sin(),
                );
            }
            (offsets, normalized)
        };

        let settings = Settings {
            lateral_variation_m: 2.0,
            ..Settings::default()
        };
        let (offsets, normalized) = sample(&settings);
        assert!(-2.0 <= offsets.iter().cloned().fold(f64::INFINITY, f64::min));
        assert!(offsets.iter().cloned().fold(f64::NEG_INFINITY, f64::max) <= 2.0);
        assert!(offsets.iter().any(|o| *o < 0.0), "min {offsets:?}");
        assert!(offsets.iter().any(|o| *o > 0.0), "max {offsets:?}");
        let period = settings.variation_period as usize;
        assert!(
            normalized
                .iter()
                .zip(&normalized[period..])
                .any(|(a, b)| (a - b).abs() > 0.1),
            "横向噪声不随 variation_period 严格重复"
        );
        let (repeat, _) = sample(&settings);
        assert_eq!(repeat, offsets, "同参数重放逐位一致");
        let seed43 = Settings {
            lateral_variation_m: 2.0,
            random_seed: 43,
            ..Settings::default()
        };
        let (different, _) = sample(&seed43);
        assert_ne!(different, offsets, "种子不同噪声不同");
        let none = Settings {
            lateral_variation_m: 0.0,
            ..Settings::default()
        };
        let (flat, _) = sample(&none);
        assert!(flat.iter().all(|o| *o == 0.0), "lateral=0 时偏移恒为 0");
    }

    /// Ported from `test_motion.py:61-68` `test_lateral_motion_keeps_route_nodes`.
    #[test]
    fn test_lateral_motion_keeps_route_nodes() {
        let points = [
            Point::new(0.0, 0.0),
            Point::new(0.0, 0.01),
            Point::new(0.0, 0.02),
        ];
        let settings = Settings {
            speed_kmh: 3.6,
            speed_variation_pct: 0.0,
            lateral_variation_m: 2.0,
            ..Settings::default()
        };
        let mut motion = Motion::new(&points, &settings);
        // motion.lengths[i] equals distance_meters(points[i], points[i + 1]).
        let first = distance_meters(points[0], points[1]);
        let result = motion.advance(first, &settings);
        assert!(
            distance_meters(result.point, points[1]) < 1e-6,
            "首个节点不偏移"
        );
        let second = distance_meters(points[1], points[2]);
        let result = motion.advance(second, &settings);
        assert!(result.done);
        assert!(
            distance_meters(result.point, points[2]) < 1e-6,
            "终点不偏移"
        );
    }

    /// Verifies resume continues from saved progress rather than resetting to the route origin.
    #[test]
    fn test_motion_resume_from_saved_progress() {
        let points = route_points(&ROUTE_A).unwrap();
        let settings = Settings {
            speed_kmh: 3.6,
            speed_variation_pct: 0.0,
            lateral_variation_m: 0.0,
            ..Settings::default()
        };
        let mut original = Motion::new(&points, &settings);
        original.advance(30.0, &settings);
        let (distance, elapsed) = (original.distance(), original.elapsed());
        let mut resumed = Motion::resume(&points, &settings, distance, elapsed, original.laps());
        assert!((resumed.distance() - distance).abs() < 1e-9);
        assert!((resumed.elapsed() - elapsed).abs() < 1e-9);
        // dt=0 queries the current position, used by playback start as the initial injection point.
        let point = resumed.advance(0.0, &settings).point;
        let expected = original.advance(0.0, &settings).point;
        assert!(distance_meters(point, expected) < 0.001);
        assert!(resumed.advance(0.0, &settings).point != points[0]);
    }

    /// Ported from `test_motion.py:71-74` `test_gpx_validation`.
    #[test]
    fn test_gpx_validation() {
        let rtept =
            "<gpx><rte><rtept lat=\"1\" lon=\"2\"/><rtept lat=\"1.1\" lon=\"2\"/></rte></gpx>";
        let points = parse_gpx(rtept).unwrap();
        assert_eq!(points.len(), 2);
        // '<gpx/>': empty track -> route_points returns NodeCount (web.py:28).
        assert!(matches!(
            parse_gpx("<gpx/>"),
            Err(GpxError::Route(RouteError::NodeCount))
        ));
        // '<!DOCTYPE x><gpx/>': case-insensitive entity/DOCTYPE rejection.
        assert!(matches!(
            parse_gpx("<!DOCTYPE x><gpx/>"),
            Err(GpxError::EntityRejected)
        ));
        // '<gpx><trkpt lat="nan" lon="0"/></gpx>': single point -> NodeCount (Python ValueError).
        assert!(matches!(
            parse_gpx("<gpx><trkpt lat=\"nan\" lon=\"0\"/></gpx>"),
            Err(GpxError::Route(_))
        ));
    }
}
