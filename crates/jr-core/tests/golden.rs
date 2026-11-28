//! Golden tests against fixtures generated via `python3 -I` from `reference/mockrunning`
//! (see each fixture's `generated_by` field for the exact command).
//!
//! Floating-point assertions require bit-exact equality: both Python `json.dumps` and
//! `serde_json` (`float_roundtrip`) preserve shortest round-trip IEEE 754 representations.

use jr_core::{
    GpxError, Motion, Point, Settings, bearing_radians, distance_meters, interpolate, offset_point,
    parse_gpx, route_points,
};
use serde::Deserialize;
use std::collections::BTreeMap;

/// Fixture point in `{"lat": .., "lng": ..}` wire format (mirrors `motion.py` input).
#[derive(Debug, Deserialize)]
struct RouteDict {
    lat: f64,
    lng: f64,
}

impl RouteDict {
    fn point(&self) -> Point {
        Point::new(self.lat, self.lng)
    }
}

// ---------- pyrandom.json ----------

#[derive(Deserialize)]
struct PyRandomFixture {
    generated_by: String,
    int_seeds: BTreeMap<String, SeedVectors>,
    str_seeds: BTreeMap<String, SeedVectors>,
}

#[derive(Deserialize)]
struct SeedVectors {
    random: Vec<f64>,
    #[serde(default)]
    u32: Vec<u32>,
}

// ---------- math.json ----------

#[derive(Deserialize)]
struct MathFixture {
    distance_bearing: Vec<DistanceBearing>,
    interpolate: Vec<InterpolateCase>,
    offset: Vec<OffsetCase>,
}

#[derive(Deserialize)]
struct DistanceBearing {
    a: [f64; 2],
    b: [f64; 2],
    distance: f64,
    bearing: f64,
}

#[derive(Deserialize)]
struct InterpolateCase {
    a: [f64; 2],
    b: [f64; 2],
    fraction: f64,
    result: [f64; 2],
}

#[derive(Deserialize)]
struct OffsetCase {
    point: [f64; 2],
    north_m: f64,
    east_m: f64,
    result: [f64; 2],
}

// ---------- settings.json ----------

#[derive(Deserialize)]
struct SettingsFixture {
    parse_ok: Vec<ParseOk>,
    parse_errors: Vec<ParseErrorCase>,
    routes_ok: Vec<RoutesOk>,
    routes_errors: Vec<RoutesErrorCase>,
}

#[derive(Deserialize)]
struct ParseOk {
    input: serde_json::Value,
    expected: ExpectedSettings,
}

#[derive(Deserialize)]
struct ExpectedSettings {
    speed_kmh: f64,
    interval: f64,
    speed_variation_pct: f64,
    lateral_variation_m: f64,
    variation_period: f64,
    #[serde(rename = "loop")]
    loop_: bool,
    random_seed: i64,
}

#[derive(Deserialize)]
struct ParseErrorCase {
    input: serde_json::Value,
    error: String,
}

#[derive(Deserialize)]
struct RoutesOk {
    input: Vec<RouteDict>,
    expected: Vec<[f64; 2]>,
}

#[derive(Deserialize)]
struct RoutesErrorCase {
    input: Vec<RouteDict>,
    error: String,
}

// ---------- motion.json ----------

#[derive(Deserialize)]
struct MotionFixture {
    generated_by: String,
    cases: Vec<MotionCase>,
}

#[derive(Deserialize)]
struct MotionCase {
    name: String,
    route: Vec<RouteDict>,
    settings: serde_json::Value,
    dts: Vec<f64>,
    steps: Vec<StepRecord>,
    #[serde(rename = "final")]
    final_state: FinalState,
}

#[derive(Deserialize)]
struct StepRecord {
    lat: f64,
    lng: f64,
    speed: f64,
    done: bool,
}

#[derive(Deserialize)]
struct FinalState {
    total: f64,
    distance: f64,
    elapsed: f64,
    laps: u64,
}

// ---------- gpx.json ----------

#[derive(Deserialize)]
struct GpxFixture {
    generated_by: String,
    ok: Vec<GpxOk>,
    errors: Vec<GpxErrorCase>,
}

#[derive(Deserialize)]
struct GpxOk {
    name: String,
    input: String,
    expected: Vec<[f64; 2]>,
}

#[derive(Deserialize)]
struct GpxErrorCase {
    name: String,
    input: String,
    error: String,
}

fn load<T: for<'de> Deserialize<'de>>(name: &str) -> T {
    let text = match name {
        "pyrandom" => include_str!("fixtures/pyrandom.json"),
        "math" => include_str!("fixtures/math.json"),
        "settings" => include_str!("fixtures/settings.json"),
        "motion" => include_str!("fixtures/motion.json"),
        "gpx" => include_str!("fixtures/gpx.json"),
        other => panic!("unknown fixture {other}"),
    };
    serde_json::from_str(text).unwrap_or_else(|error| panic!("fixture {name} is invalid: {error}"))
}

#[test]
fn golden_pyrandom_matches_python() {
    let fixture: PyRandomFixture = load("pyrandom");
    assert!(
        fixture.generated_by.contains("python3 -I"),
        "record the generator command"
    );
    for (seed, vectors) in &fixture.int_seeds {
        let seed: u32 = seed
            .parse()
            .unwrap_or_else(|error| panic!("bad seed {seed}: {error}"));
        let mut rng = jr_core::pyrandom::PyRandom::new(seed);
        for (step, expected) in vectors.random.iter().enumerate() {
            assert_eq!(
                rng.random(),
                *expected,
                "PyRandom::new({seed}) random() #{step}"
            );
        }
        let mut raw = jr_core::pyrandom::PyRandom::new(seed);
        for (step, expected) in vectors.u32.iter().enumerate() {
            assert_eq!(
                raw.genrand_u32(),
                *expected,
                "PyRandom::new({seed}) genrand_u32 #{step}"
            );
        }
    }
    for (key, vectors) in &fixture.str_seeds {
        let mut rng = jr_core::pyrandom::PyRandom::from_str_seed(key);
        for (step, expected) in vectors.random.iter().enumerate() {
            assert_eq!(
                rng.random(),
                *expected,
                "PyRandom::from_str_seed({key:?}) random() #{step}"
            );
        }
    }
}

#[test]
fn golden_math_matches_python() {
    let fixture: MathFixture = load("math");
    for case in &fixture.distance_bearing {
        let (a, b) = (
            Point::new(case.a[0], case.a[1]),
            Point::new(case.b[0], case.b[1]),
        );
        assert_eq!(
            distance_meters(a, b),
            case.distance,
            "distance {a:?} -> {b:?}"
        );
        assert_eq!(
            bearing_radians(a, b),
            case.bearing,
            "bearing {a:?} -> {b:?}"
        );
    }
    for case in &fixture.interpolate {
        let (a, b) = (
            Point::new(case.a[0], case.a[1]),
            Point::new(case.b[0], case.b[1]),
        );
        assert_eq!(
            interpolate(a, b, case.fraction),
            Point::new(case.result[0], case.result[1]),
            "interpolate {a:?} -> {b:?} @ {}",
            case.fraction
        );
    }
    for case in &fixture.offset {
        let point = Point::new(case.point[0], case.point[1]);
        assert_eq!(
            offset_point(point, case.north_m, case.east_m),
            Point::new(case.result[0], case.result[1]),
            "offset {point:?} north {} east {}",
            case.north_m,
            case.east_m
        );
    }
}

#[test]
fn golden_settings_parse_matches_python() {
    let fixture: SettingsFixture = load("settings");
    for case in &fixture.parse_ok {
        let settings = Settings::parse(&case.input)
            .unwrap_or_else(|error| panic!("parse {:?} unexpectedly failed: {error}", case.input));
        let expected = &case.expected;
        assert_eq!(
            settings.speed_kmh, expected.speed_kmh,
            "input {:?}",
            case.input
        );
        assert_eq!(
            settings.interval, expected.interval,
            "input {:?}",
            case.input
        );
        assert_eq!(
            settings.speed_variation_pct, expected.speed_variation_pct,
            "input {:?}",
            case.input
        );
        assert_eq!(
            settings.lateral_variation_m, expected.lateral_variation_m,
            "input {:?}",
            case.input
        );
        assert_eq!(
            settings.variation_period, expected.variation_period,
            "input {:?}",
            case.input
        );
        assert_eq!(settings.loop_, expected.loop_, "input {:?}", case.input);
        assert_eq!(
            settings.random_seed, expected.random_seed,
            "input {:?}",
            case.input
        );
    }
    for case in &fixture.parse_errors {
        let error = match Settings::parse(&case.input) {
            Ok(_) => panic!("case {:?} unexpectedly parsed", case.input),
            Err(error) => error,
        };
        assert_eq!(error.to_string(), case.error, "input {:?}", case.input);
    }
    for case in &fixture.routes_ok {
        let points: Vec<Point> = case.input.iter().map(RouteDict::point).collect();
        let route = route_points(&points)
            .unwrap_or_else(|error| panic!("route {:?} unexpectedly failed: {error}", case.input));
        let expected: Vec<Point> = case
            .expected
            .iter()
            .map(|p| Point::new(p[0], p[1]))
            .collect();
        assert_eq!(route, expected, "route {:?}", case.input);
    }
    for case in &fixture.routes_errors {
        let points: Vec<Point> = case.input.iter().map(RouteDict::point).collect();
        let error = match route_points(&points) {
            Ok(_) => panic!("route {:?} unexpectedly parsed", case.input),
            Err(error) => error,
        };
        assert_eq!(error.to_string(), case.error, "route {:?}", case.input);
    }
}

#[test]
fn golden_motion_advance_matches_python() {
    let fixture: MotionFixture = load("motion");
    assert!(
        fixture.generated_by.contains("python3 -I"),
        "record the generator command"
    );
    for case in &fixture.cases {
        let points: Vec<Point> = case.route.iter().map(RouteDict::point).collect();
        let settings = Settings::parse(&case.settings)
            .unwrap_or_else(|error| panic!("case {}: bad settings: {error}", case.name));
        let mut motion = Motion::new(&points, &settings);
        assert_eq!(
            motion.total(),
            case.final_state.total,
            "case {} total",
            case.name
        );
        for (step, expected) in case.steps.iter().enumerate() {
            let dt = case.dts[step];
            let output = motion.advance(dt, &settings);
            assert_eq!(
                output.point.latitude, expected.lat,
                "case {} step {step} lat",
                case.name
            );
            assert_eq!(
                output.point.longitude, expected.lng,
                "case {} step {step} lng",
                case.name
            );
            assert_eq!(
                output.speed_kmh, expected.speed,
                "case {} step {step} speed",
                case.name
            );
            assert_eq!(
                output.done, expected.done,
                "case {} step {step} done",
                case.name
            );
        }
        assert_eq!(
            motion.distance(),
            case.final_state.distance,
            "case {} distance",
            case.name
        );
        assert_eq!(
            motion.elapsed(),
            case.final_state.elapsed,
            "case {} elapsed",
            case.name
        );
        assert_eq!(
            motion.laps(),
            case.final_state.laps,
            "case {} laps",
            case.name
        );
    }
}

#[test]
fn golden_parse_gpx_matches_python() {
    let fixture: GpxFixture = load("gpx");
    assert!(
        fixture.generated_by.contains("python3 -I"),
        "record the generator command"
    );
    for case in &fixture.ok {
        let points = parse_gpx(&case.input)
            .unwrap_or_else(|error| panic!("case {}: unexpected error: {error}", case.name));
        let expected: Vec<Point> = case
            .expected
            .iter()
            .map(|p| Point::new(p[0], p[1]))
            .collect();
        assert_eq!(points, expected, "case {}", case.name);
    }
    for case in &fixture.errors {
        let error = match parse_gpx(&case.input) {
            Ok(points) => panic!(
                "case {} unexpectedly parsed to {} points",
                case.name,
                points.len()
            ),
            Err(error) => error,
        };
        assert_eq!(error.to_string(), case.error, "case {}", case.name);
    }
}

#[test]
fn golden_gpx_rejects_oversized_input() {
    // Omitted from fixtures due to 2 MB size; 2_000_001 chars must be rejected.
    let oversized = format!("<gpx/>{}", "x".repeat(1_999_995));
    assert_eq!(oversized.chars().count(), 2_000_001);
    match parse_gpx(&oversized) {
        Err(GpxError::TooLarge) => {}
        other => panic!("expected TooLarge, got {other:?}"),
    }
    // Exactly 2_000_000 chars passes the length guard and reaches route_points (web.py:19-28).
    // Leading whitespace is valid XML prolog, ensuring rejection occurs after XML parsing.
    let boundary = format!("{}<gpx/>", " ".repeat(1_999_994));
    assert_eq!(boundary.chars().count(), 2_000_000);
    match parse_gpx(&boundary) {
        Err(GpxError::Route(jr_core::RouteError::NodeCount)) => {}
        other => panic!("expected Route(NodeCount), got {other:?}"),
    }
}
