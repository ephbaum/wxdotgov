//! End-to-end tests that run the compiled binary.
//!
//! Everything under `src/tests/` drives library functions in-process. These
//! instead spawn `wxdotgov` itself and assert on what a user or a shell script
//! actually observes: the exit status, and which stream each line lands on.
//! Progress goes to stderr and only the forecast to stdout, so that
//! `wxdotgov --zip 98101 > forecast.txt` captures just the forecast; nothing
//! else would notice that regressing.
//!
//! Both upstreams are served by local `mockito` servers, selected with the
//! `WXDOTGOV_NOMINATIM_URL` and `WXDOTGOV_NWS_URL` overrides. The two services
//! get separate servers so a mix-up between the overrides cannot pass. Every
//! mock that should be hit is asserted, which is also what keeps these hermetic:
//! if an override stopped working the binary would go to the real services and
//! the assertion would fail rather than the test quietly passing online.
//!
//! Fixtures in `tests/fixtures/` are trimmed live responses, kept with the
//! fields this tool ignores. The hourly casing bug (#19) survived because a mock
//! disagreed with the real API; recorded shapes are the guard against that.

use std::process::{Command, Output};

use mockito::{Matcher, Mock, Server, ServerGuard};

const NOMINATIM_SEARCH: &str = include_str!("fixtures/nominatim_search.json");
const POINTS: &str = include_str!("fixtures/points.json");
const FORECAST: &str = include_str!("fixtures/forecast.json");
const FORECAST_HOURLY: &str = include_str!("fixtures/forecast_hourly.json");

const POINTS_PATH: &str = "/points/47.6101,-122.3421";
const FORECAST_PATH: &str = "/gridpoints/SEW/125,68/forecast";
const HOURLY_PATH: &str = "/gridpoints/SEW/125,68/forecast/hourly";

/// Exit status `main` produces when it returns `Err`, via `Termination`.
const EXIT_ERROR: i32 = 1;
/// Exit status clap uses for usage errors.
const EXIT_USAGE: i32 = 2;

/// Variables that would route the binary's requests somewhere other than the
/// mock servers, or force colour regardless of whether stdout is a terminal.
const SCRUBBED_ENV: &[&str] = &[
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "WXDOTGOV_USER_AGENT",
    "CLICOLOR_FORCE",
    "CLICOLOR",
    "NO_COLOR",
];

/// A Nominatim server and an NWS server, both local.
struct Upstreams {
    nominatim: ServerGuard,
    nws: ServerGuard,
}

impl Upstreams {
    fn new() -> Self {
        Self {
            nominatim: Server::new(),
            nws: Server::new(),
        }
    }

    /// Serve `body` for the geocoding request `q`, asserting the query shape
    /// and the identifying User-Agent Nominatim's usage policy requires.
    fn nominatim_search(&mut self, q: &str, status: usize, body: &str) -> Mock {
        self.nominatim
            .mock("GET", "/search")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("q".into(), q.into()),
                Matcher::UrlEncoded("format".into(), "json".into()),
                Matcher::UrlEncoded("limit".into(), "1".into()),
            ]))
            .match_header(
                "user-agent",
                Matcher::Regex(format!(r"^wxdotgov/{} \(", env!("CARGO_PKG_VERSION"))),
            )
            .with_status(status)
            .with_header("content-type", "application/json; charset=utf-8")
            .with_body(body)
            .expect(1)
            .create()
    }

    fn nws_get(&mut self, path: &str, status: usize, body: &str) -> Mock {
        self.nws
            .mock("GET", path)
            .match_header("accept", "application/geo+json")
            .with_status(status)
            .with_header("content-type", "application/geo+json")
            .with_body(body)
            .expect(1)
            .create()
    }

    /// The `/points` response, with its forecast URLs pointing back at the
    /// mock NWS server the way the real ones point at api.weather.gov.
    fn points_ok(&mut self) -> Mock {
        let body = POINTS.replace("{{NWS}}", &self.nws.url());
        self.nws_get(POINTS_PATH, 200, &body)
    }

    /// The happy path through `/points` for a detailed forecast.
    fn seattle_detailed(&mut self) -> [Mock; 3] {
        [
            self.nominatim_search("98101, USA", 200, NOMINATIM_SEARCH),
            self.points_ok(),
            self.nws_get(FORECAST_PATH, 200, FORECAST),
        ]
    }

    /// The happy path through `/points` for an hourly forecast.
    fn seattle_hourly(&mut self) -> [Mock; 3] {
        [
            self.nominatim_search("98101, USA", 200, NOMINATIM_SEARCH),
            self.points_ok(),
            self.nws_get(HOURLY_PATH, 200, FORECAST_HOURLY),
        ]
    }

    fn run(&self, args: &[&str]) -> Output {
        run_with(&self.nominatim.url(), &self.nws.url(), args)
    }
}

/// A mock that fails its assertion if `server` receives any request at all.
fn untouched(server: &mut ServerGuard) -> Mock {
    server.mock("GET", Matcher::Any).expect(0).create()
}

fn run_with(nominatim: &str, nws: &str, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_wxdotgov"));
    for var in SCRUBBED_ENV {
        cmd.env_remove(var);
    }
    cmd.env("WXDOTGOV_NOMINATIM_URL", nominatim)
        .env("WXDOTGOV_NWS_URL", nws)
        .args(args)
        .output()
        .expect("failed to spawn the wxdotgov binary")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is not UTF-8")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("stderr is not UTF-8")
}

/// Assert the exit code, dumping both streams on mismatch since the code alone
/// says nothing about why.
#[track_caller]
fn assert_exit(output: &Output, code: i32) {
    assert_eq!(
        output.status.code(),
        Some(code),
        "unexpected exit status\n--- stdout ---\n{}\n--- stderr ---\n{}",
        stdout(output),
        stderr(output),
    );
}

#[test]
fn zip_detailed_forecast_goes_to_stdout_and_progress_to_stderr() {
    let mut up = Upstreams::new();
    let mocks = up.seattle_detailed();

    let output = up.run(&["--zip", "98101"]);

    assert_exit(&output, 0);
    for mock in &mocks {
        mock.assert();
    }

    let out = stdout(&output);
    assert!(out.starts_with("\nWeather Forecast:\n\n"), "stdout: {out}");
    assert!(
        out.contains(
            "This Afternoon: Rain. Cloudy, with a high near 46. \
             South wind 5 to 9 mph. Chance of precipitation is 80%.\n"
        ),
        "stdout: {out}"
    );
    assert!(out.contains("Tonight: Rain likely."), "stdout: {out}");
    assert!(out.contains("Wednesday: A slight chance"), "stdout: {out}");
    // Three periods is under the default limit: nothing withheld.
    assert!(!out.contains("not shown"), "stdout: {out}");

    let err = stderr(&output);
    assert!(
        err.contains("Location found: 98101, Seattle, King County, Washington, United States\n"),
        "stderr: {err}"
    );
    let forecast_url = format!("{}{FORECAST_PATH}", up.nws.url());
    assert!(
        err.contains(&format!("Fetching forecast from: {forecast_url}\n")),
        "stderr: {err}"
    );

    // The point of the stream split: neither progress line may leak to stdout.
    assert!(!out.contains("Location found"), "stdout: {out}");
    assert!(!out.contains("Fetching forecast"), "stdout: {out}");
    assert!(!out.contains(&forecast_url), "stdout: {out}");
}

#[test]
fn city_and_state_are_sent_as_one_query() {
    let mut up = Upstreams::new();
    let mocks = [
        up.nominatim_search("Seattle, WA, USA", 200, NOMINATIM_SEARCH),
        up.points_ok(),
        up.nws_get(FORECAST_PATH, 200, FORECAST),
    ];

    let output = up.run(&["--city", "Seattle", "--state", "WA"]);

    assert_exit(&output, 0);
    for mock in &mocks {
        mock.assert();
    }
    assert!(stdout(&output).contains("Tonight: Rain likely."));
}

#[test]
fn hourly_forecast_uses_the_hourly_url() {
    let mut up = Upstreams::new();
    let mocks = up.seattle_hourly();
    let detailed = up.nws.mock("GET", FORECAST_PATH).expect(0).create();

    let output = up.run(&["--zip", "98101", "--forecast-type", "hourly"]);

    assert_exit(&output, 0);
    for mock in &mocks {
        mock.assert();
    }
    detailed.assert();

    let out = stdout(&output);
    assert!(
        out.starts_with("\nHourly Weather Forecast:\n\n"),
        "stdout: {out}"
    );
    assert!(
        out.contains("2026-12-22T13:00:00-08:00: 46°F | Light Rain | Wind: 7 mph S\n"),
        "stdout: {out}"
    );
    assert!(
        out.contains("2026-12-22T17:00:00-08:00: 42°F | Mostly Cloudy | Wind: 3 mph SW\n"),
        "stdout: {out}"
    );

    let err = stderr(&output);
    assert!(
        err.contains(&format!(
            "Fetching forecast from: {}{HOURLY_PATH}\n",
            up.nws.url()
        )),
        "stderr: {err}"
    );
}

#[test]
fn limit_truncates_and_says_how_many_were_withheld() {
    let mut up = Upstreams::new();
    let mocks = up.seattle_hourly();

    let output = up.run(&["--zip", "98101", "--forecast-type", "hourly", "-n", "2"]);

    assert_exit(&output, 0);
    for mock in &mocks {
        mock.assert();
    }

    let out = stdout(&output);
    assert!(out.contains("2026-12-22T13:00:00-08:00:"), "stdout: {out}");
    assert!(out.contains("2026-12-22T14:00:00-08:00:"), "stdout: {out}");
    assert!(!out.contains("2026-12-22T15:00:00-08:00:"), "stdout: {out}");
    assert!(
        out.ends_with("... 3 more period(s) not shown (use --limit 0 to show all)\n"),
        "stdout: {out}"
    );
}

#[test]
fn limit_zero_prints_every_period_without_a_note() {
    let mut up = Upstreams::new();
    let mocks = up.seattle_hourly();

    let output = up.run(&[
        "--zip",
        "98101",
        "--forecast-type",
        "hourly",
        "--limit",
        "0",
    ]);

    assert_exit(&output, 0);
    for mock in &mocks {
        mock.assert();
    }

    let out = stdout(&output);
    assert_eq!(out.matches("2026-12-22T").count(), 5, "stdout: {out}");
    assert!(!out.contains("not shown"), "stdout: {out}");
}

#[test]
fn pretty_output_carries_no_ansi_escapes_when_piped() {
    let mut up = Upstreams::new();
    let mocks = up.seattle_detailed();

    let output = up.run(&["--zip", "98101", "--pretty"]);

    assert_exit(&output, 0);
    for mock in &mocks {
        mock.assert();
    }

    // stdout is a pipe here, exactly as in `wxdotgov --pretty > out.txt`: the
    // pretty layout should survive and the colour should not.
    let out = stdout(&output);
    assert!(out.contains("\nTonight\nRain likely."), "stdout: {out}");
    assert!(
        !out.contains('\x1b'),
        "ANSI escape in piped stdout: {out:?}"
    );
}

#[test]
fn nominatim_no_results_fails_before_contacting_nws() {
    let mut up = Upstreams::new();
    let search = up.nominatim_search("00000, USA", 200, "[]");
    let nws = untouched(&mut up.nws);

    let output = up.run(&["--zip", "00000"]);

    assert_exit(&output, EXIT_ERROR);
    search.assert();
    nws.assert();

    assert!(output.stdout.is_empty(), "stdout: {}", stdout(&output));
    let err = stderr(&output);
    assert!(
        err.contains("No location found. Make sure your query is correct."),
        "stderr: {err}"
    );
}

#[test]
fn nominatim_rate_limit_is_reported_as_such() {
    let mut up = Upstreams::new();
    let search = up.nominatim_search(
        "98101, USA",
        429,
        "<html><body>Too Many Requests</body></html>",
    );
    let nws = untouched(&mut up.nws);

    let output = up.run(&["--zip", "98101"]);

    assert_exit(&output, EXIT_ERROR);
    search.assert();
    nws.assert();
    assert!(output.stdout.is_empty(), "stdout: {}", stdout(&output));
    assert!(stderr(&output).contains("HTTP 429"), "{}", stderr(&output));
}

#[test]
fn nws_points_server_error_exits_non_zero() {
    let mut up = Upstreams::new();
    let mocks = [
        up.nominatim_search("98101, USA", 200, NOMINATIM_SEARCH),
        up.nws_get(
            POINTS_PATH,
            500,
            r#"{"correlationId":"1a2b3c","title":"Unexpected Problem","type":"https://api.weather.gov/problems/UnexpectedProblem","status":500,"detail":"An unexpected problem has occurred."}"#,
        ),
    ];

    let output = up.run(&["--zip", "98101"]);

    assert_exit(&output, EXIT_ERROR);
    for mock in &mocks {
        mock.assert();
    }

    assert!(output.stdout.is_empty(), "stdout: {}", stdout(&output));
    let err = stderr(&output);
    assert!(err.contains("Location found:"), "stderr: {err}");
    assert!(
        err.contains("Weather.gov returned an error for points data (HTTP 500"),
        "stderr: {err}"
    );
    assert!(err.contains("Unexpected Problem"), "stderr: {err}");
}

#[test]
fn nws_forecast_server_error_exits_non_zero() {
    let mut up = Upstreams::new();
    let mocks = [
        up.nominatim_search("98101, USA", 200, NOMINATIM_SEARCH),
        up.points_ok(),
        up.nws_get(FORECAST_PATH, 503, ""),
    ];

    let output = up.run(&["--zip", "98101"]);

    assert_exit(&output, EXIT_ERROR);
    for mock in &mocks {
        mock.assert();
    }

    assert!(output.stdout.is_empty(), "stdout: {}", stdout(&output));
    let err = stderr(&output);
    assert!(
        err.contains("Weather.gov returned an error for forecast (HTTP 503"),
        "stderr: {err}"
    );
    assert!(err.contains("<no response body>"), "stderr: {err}");
}

#[test]
fn invalid_state_fails_without_any_network_request() {
    let mut up = Upstreams::new();
    let nominatim = untouched(&mut up.nominatim);
    let nws = untouched(&mut up.nws);

    let output = up.run(&["--city", "Seattle", "--state", "Bananas"]);

    assert_exit(&output, EXIT_ERROR);
    nominatim.assert();
    nws.assert();
    assert!(output.stdout.is_empty(), "stdout: {}", stdout(&output));
    assert!(stderr(&output).contains("'Bananas' is not a valid US state"));
}

#[test]
fn invalid_zip_fails_without_any_network_request() {
    let mut up = Upstreams::new();
    let nominatim = untouched(&mut up.nominatim);
    let nws = untouched(&mut up.nws);

    let output = up.run(&["--zip", "abcde"]);

    assert_exit(&output, EXIT_ERROR);
    nominatim.assert();
    nws.assert();
    assert!(output.stdout.is_empty(), "stdout: {}", stdout(&output));
    assert!(
        stderr(&output).contains("'abcde' is not a valid US ZIP code"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn malformed_override_names_the_variable() {
    let mut nws = Server::new();
    let untouched_nws = untouched(&mut nws);

    let output = run_with("not a url", &nws.url(), &["--zip", "98101"]);

    assert_exit(&output, EXIT_ERROR);
    untouched_nws.assert();
    assert!(
        stderr(&output).contains("WXDOTGOV_NOMINATIM_URL is not a valid URL"),
        "{}",
        stderr(&output)
    );
}

/// Usage errors never reach the network, so these use addresses nothing
/// listens on rather than mock servers.
const UNREACHABLE: &str = "http://127.0.0.1:9";

#[test]
fn no_arguments_prints_help_and_exits_with_usage_error() {
    let output = run_with(UNREACHABLE, UNREACHABLE, &[]);

    assert_exit(&output, EXIT_USAGE);
    assert!(output.stdout.is_empty(), "stdout: {}", stdout(&output));
    assert!(stderr(&output).contains("Usage:"), "{}", stderr(&output));
}

#[test]
fn missing_location_is_a_usage_error() {
    let output = run_with(UNREACHABLE, UNREACHABLE, &["--state", "WA"]);

    assert_exit(&output, EXIT_USAGE);
    assert!(output.stdout.is_empty(), "stdout: {}", stdout(&output));
    let err = stderr(&output);
    assert!(
        err.contains("the following required arguments were not provided"),
        "stderr: {err}"
    );
    assert!(err.contains("--zip"), "stderr: {err}");
}

#[test]
fn zip_and_city_together_are_a_usage_error() {
    let output = run_with(
        UNREACHABLE,
        UNREACHABLE,
        &["--zip", "98101", "--city", "Seattle"],
    );

    assert_exit(&output, EXIT_USAGE);
    assert!(
        stderr(&output).contains("cannot be used with"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn version_flag_reports_the_crate_version() {
    let output = run_with(UNREACHABLE, UNREACHABLE, &["--version"]);

    assert_exit(&output, 0);
    assert_eq!(
        stdout(&output),
        concat!("wxdotgov ", env!("CARGO_PKG_VERSION"), "\n")
    );
}
