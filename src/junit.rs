use quick_xml::events::Event;
use quick_xml::Reader;
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone, Default)]
pub struct TestSuite {
    pub name: String,
    pub tests: i64,
    pub failures: i64,
    pub errors: i64,
    pub skipped: i64,
    pub time: f64,
    pub testcases: Vec<TestCase>,
}

#[derive(Debug, Clone, Default)]
pub struct TestCase {
    pub classname: String,
    pub name: String,
    pub file: String,
    pub time: f64,
    pub status: TestCaseStatus,
}

#[derive(Debug, Clone, Default)]
pub enum TestCaseStatus {
    #[default]
    Passed,
    Failed,
    Errored,
    Skipped,
}

pub fn parse_junit_file(path: &Path) -> Vec<TestSuite> {
    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[junit] Failed to read {}: {e}", path.display());
            return Vec::new();
        }
    };
    parse_junit_xml(&content)
}

pub fn parse_junit_xml(content: &str) -> Vec<TestSuite> {
    let mut reader = Reader::from_str(content);
    reader.config_mut().trim_text(true);

    let mut suites = Vec::new();
    let mut current_suite: Option<TestSuite> = None;
    let mut current_case: Option<TestCase> = None;
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                match e.name().as_ref() {
                    b"testsuite" => {
                        let mut suite = TestSuite::default();
                        for attr in e.attributes().flatten() {
                            match attr.key.as_ref() {
                                b"name" => suite.name = attr_value(&attr),
                                b"tests" => suite.tests = attr_value(&attr).parse().unwrap_or(0),
                                b"failures" => suite.failures = attr_value(&attr).parse().unwrap_or(0),
                                b"errors" => suite.errors = attr_value(&attr).parse().unwrap_or(0),
                                b"skipped" => suite.skipped = attr_value(&attr).parse().unwrap_or(0),
                                b"time" => suite.time = attr_value(&attr).parse().unwrap_or(0.0),
                                _ => {}
                            }
                        }
                        current_suite = Some(suite);
                    }
                    b"testcase" => {
                        let mut case = TestCase::default();
                        for attr in e.attributes().flatten() {
                            match attr.key.as_ref() {
                                b"classname" => case.classname = attr_value(&attr),
                                b"name" => case.name = attr_value(&attr),
                                b"file" => case.file = attr_value(&attr),
                                b"time" => case.time = attr_value(&attr).parse().unwrap_or(0.0),
                                _ => {}
                            }
                        }
                        current_case = Some(case);
                    }
                    b"failure" => {
                        if let Some(c) = &mut current_case {
                            c.status = TestCaseStatus::Failed;
                        }
                    }
                    b"error" => {
                        if let Some(c) = &mut current_case {
                            c.status = TestCaseStatus::Errored;
                        }
                    }
                    b"skipped" => {
                        if let Some(c) = &mut current_case {
                            c.status = TestCaseStatus::Skipped;
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(e)) => {
                match e.name().as_ref() {
                    b"testcase" => {
                        if let Some(c) = current_case.take() {
                            if let Some(s) = &mut current_suite {
                                s.testcases.push(c);
                            }
                        }
                    }
                    b"testsuite" => {
                        if let Some(s) = current_suite.take() {
                            suites.push(s);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                if e.name().as_ref() == b"testcase" {
                    let mut case = TestCase::default();
                    for attr in e.attributes().flatten() {
                        match attr.key.as_ref() {
                            b"classname" => case.classname = attr_value(&attr),
                            b"name" => case.name = attr_value(&attr),
                            b"file" => case.file = attr_value(&attr),
                            b"time" => case.time = attr_value(&attr).parse().unwrap_or(0.0),
                            _ => {}
                        }
                    }
                    if let Some(s) = &mut current_suite {
                        s.testcases.push(case);
                    }
                }
                if e.name().as_ref() == b"failure" {
                    if let Some(c) = &mut current_case {
                        c.status = TestCaseStatus::Failed;
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                eprintln!("[junit] XML parse error: {e}");
                break;
            }
            _ => {}
        }
        buf.clear();
    }

    suites
}

fn attr_value(attr: &quick_xml::events::attributes::Attribute) -> String {
    String::from_utf8_lossy(attr.value.as_ref()).to_string()
}

pub struct FileTiming {
    pub path: String,
    pub duration_ms: u64,
    pub example_count: usize,
    pub pass_count: usize,
    pub fail_count: usize,
}

pub fn extract_file_timings(suites: &[TestSuite]) -> Vec<FileTiming> {
    let mut map: HashMap<String, FileTiming> = HashMap::new();

    for suite in suites {
        for case in &suite.testcases {
            let raw = if case.file.is_empty() {
                case.classname.as_str()
            } else {
                case.file.as_str()
            };
            // Normalize to the repo-relative form used everywhere else (discovery,
            // partitioner, timing cache). RspecJunitFormatter emits "./engines/…";
            // the cache keys on "engines/…", so strip the leading "./".
            let file = raw.trim_start_matches("./").to_string();
            let entry = map.entry(file.clone()).or_insert_with(|| FileTiming {
                path: file,
                duration_ms: 0,
                example_count: 0,
                pass_count: 0,
                fail_count: 0,
            });
            entry.duration_ms += (case.time * 1000.0) as u64;
            entry.example_count += 1;
            match case.status {
                TestCaseStatus::Passed => entry.pass_count += 1,
                TestCaseStatus::Failed => entry.fail_count += 1,
                TestCaseStatus::Errored => entry.fail_count += 1,
                TestCaseStatus::Skipped => {}
            }
        }
    }

    let mut result: Vec<FileTiming> = map.into_values().collect();
    result.sort_by(|a, b| a.path.cmp(&b.path));
    result
}

pub fn merge_junit_xml(
    suites_by_worker: Vec<(usize, Vec<TestSuite>)>,
    output_path: &Path,
) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::File::create(output_path)?;
    writeln!(file, r#"<?xml version="1.0" encoding="UTF-8"?>"#)?;
    writeln!(file, r#"<testsuites>"#)?;

    let mut total_tests = 0i64;
    let mut total_failures = 0i64;
    let mut total_errors = 0i64;
    let mut total_skipped = 0i64;
    let mut total_time = 0.0f64;

    for (worker_id, suites) in &suites_by_worker {
        for suite in suites {
            let name = if suite.name.is_empty() {
                format!("worker_{worker_id}")
            } else {
                suite.name.clone()
            };
            writeln!(
                file,
                r#"<testsuite tests="{}" failures="{}" errors="{}" skipped="{}" time="{:.4}" name="{}" hostname="worker_{}">"#,
                suite.tests, suite.failures, suite.errors, suite.skipped, suite.time, name, worker_id
            )?;
            total_tests += suite.tests;
            total_failures += suite.failures;
            total_errors += suite.errors;
            total_skipped += suite.skipped;
            total_time += suite.time;

            for case in &suite.testcases {
                let time_attr = format!("time=\"{:.4}\"", case.time);
                let classname_attr = if case.classname.is_empty() {
                    String::new()
                } else {
                    format!(" classname=\"{}\"", xml_escape(&case.classname))
                };
                let name_attr = format!("name=\"{}\"", xml_escape(&case.name));
                let file_attr = if case.file.is_empty() {
                    String::new()
                } else {
                    format!(" file=\"{}\"", xml_escape(&case.file))
                };

                match case.status {
                    TestCaseStatus::Passed => {
                        writeln!(file, "  <testcase {classname_attr} {name_attr} {file_attr} {time_attr} />")?;
                    }
                    TestCaseStatus::Failed => {
                        writeln!(file, "  <testcase {classname_attr} {name_attr} {file_attr} {time_attr}>")?;
                        writeln!(file, "    <failure />")?;
                        writeln!(file, "  </testcase>")?;
                    }
                    TestCaseStatus::Errored => {
                        writeln!(file, "  <testcase {classname_attr} {name_attr} {file_attr} {time_attr}>")?;
                        writeln!(file, "    <error />")?;
                        writeln!(file, "  </testcase>")?;
                    }
                    TestCaseStatus::Skipped => {
                        writeln!(file, "  <testcase {classname_attr} {name_attr} {file_attr} {time_attr}>")?;
                        writeln!(file, "    <skipped />")?;
                        writeln!(file, "  </testcase>")?;
                    }
                }
            }
            writeln!(file, "</testsuite>")?;
        }
    }

    writeln!(file, "</testsuites>")?;
    eprintln!(
        "[junit] Merged: {total_tests} tests, {total_failures} failures, {total_errors} errors, {total_skipped} skipped, {:.1}s total",
        total_time
    );
    Ok(())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}
