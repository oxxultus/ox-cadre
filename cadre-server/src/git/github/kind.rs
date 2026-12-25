// Mirrors packages/shared/src/changedFileKind.ts, including its precedence.
use regex::Regex;
use std::sync::LazyLock;
const GENERATED_FILES: &[&str] = &[
    ".terraform.lock.hcl",
    "bun.lock",
    "bun.lockb",
    "cargo.lock",
    "composer.lock",
    "deno.lock",
    "flake.lock",
    "gemfile.lock",
    "go.sum",
    "go.work.sum",
    "gradle.lockfile",
    "mix.lock",
    "module.bazel.lock",
    "npm-shrinkwrap.json",
    "package-lock.json",
    "package.resolved",
    "packages.lock.json",
    "pdm.lock",
    "pipfile.lock",
    "pixi.lock",
    "pnpm-lock.yaml",
    "podfile.lock",
    "poetry.lock",
    "pubspec.lock",
    "uv.lock",
    "yarn.lock",
];
const GENERATED_DIRS: &[&str] = &["__generated__", "_generated", "generated"];
const MOCK_DIRS: &[&str] = &[
    "__fixtures__",
    "__mocks__",
    "__snapshots__",
    "fakes",
    "fixture",
    "fixtures",
    "mock",
    "mocks",
    "stubs",
    "testdata",
];
const TEST_DIRS: &[&str] = &[
    "__tests__",
    "__test__",
    "cypress",
    "e2e",
    "evals",
    "spec",
    "specs",
    "test",
    "tests",
];
static GENERATED_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(^zz_generated\.|\.generated\.|\.gen\.|\.(g|freezed)\.dart$|\.designer\.cs$|\.g(\.i)?\.cs$|\.pb\.(gw\.)?go$|\.(pb|grpc)\.swift$|\.pb(grpc|enum|json|server)?\.dart$|_pb2(_grpc)?\.pyi?$|_pb\.(js|ts|d\.ts)$|\.pb-c\.[ch]$|\.pb\.(cc|h)$|\.min\.(js|css)$|\.([cm]?js|jsx|d\.[cm]?ts|css)\.map$)").unwrap()
});
static MOCK_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(\.snap$|\.(mocks?|fixtures?|stubs?|fakes?)\.[^.]+$)").unwrap()
});
static MOCK_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([Mm]ocks?|[Ff]ixtures?|[Ss]tubs?|[Ff]akes?)([-_.A-Z]|$)").unwrap()
});
static TEST_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(\.(test|spec|e2e|eval|stories)\.[^.]+$|\.(test|spec)-d\.[cm]?[jt]sx?$|\.(cy|story)\.[cm]?[jt]sx?$|_(tests?|spec)\.[^.]+$|^test_.+\.py$|^tests\.(py|rs)$|\.tftest\.(hcl|json)$|^conftest\.py$|^(vitest|jest)\.setup\.[^.]+$|\.bats$)").unwrap()
});
static CLASS_TEST_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"((Tests?|Spec)\.(java|kt|kts|scala|groovy|cs|php|swift|m)|Tests?\.mm)$").unwrap()
});
static CPP_FILE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\.(cc|cpp|cxx|mm|h|hpp)$").unwrap());
static CPP_UNITTEST_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)_unittests?\.[^.]+$").unwrap());
static CPP_CLASS_TEST_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Tests?\.(cc|cpp|cxx)$").unwrap());
static CPP_CLASS_TEST_DIR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(ut|ft|unittests|localtests)_").unwrap());
static STANDALONE_JS_TEST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(test|spec)\.([cm]?[jt]s|[jt]sx)$").unwrap());
static DOCS_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:readme|changelog|contributing|authors|contributors|license|licence|copying|notice)$|\.(md|mdx|markdown|rst|adoc|txt)$").unwrap()
});
static LICENSE_VARIANT_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:LICEN[SC]E|Licen[sc]e|COPYING)[-_][A-Za-z0-9_-]+(?:\.\d+)*$").unwrap()
});
static NOT_DOCS_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(requirements.*|(dev|test)-requirements|constraints.*|CMakeLists|robots|llms)\.txt$",
    )
    .unwrap()
});
static REQUIREMENTS_PATH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(^|/)requirements/[^/]+\.txt$").unwrap());

pub(super) fn classify(path: &str) -> &'static str {
    let mut parts = path.split('/');
    let name = parts.next_back().unwrap_or_default();
    let dirs: Vec<_> = parts.map(str::to_ascii_lowercase).collect();
    let inside = |names: &[&str]| dirs.iter().any(|v| names.contains(&v.as_str()));
    if GENERATED_FILES.contains(&name.to_ascii_lowercase().as_str())
        || GENERATED_NAME.is_match(name)
        || inside(GENERATED_DIRS)
    {
        "generated"
    } else if MOCK_NAME.is_match(name) || MOCK_PREFIX.is_match(name) || inside(MOCK_DIRS) {
        "mocks"
    } else if TEST_NAME.is_match(name)
        || CLASS_TEST_NAME.is_match(name)
        || STANDALONE_JS_TEST.is_match(name)
        || inside(TEST_DIRS)
        || CPP_FILE.is_match(name)
            && (CPP_UNITTEST_NAME.is_match(name)
                || inside(&["unittests"])
                || CPP_CLASS_TEST_NAME.is_match(name)
                    && dirs.iter().any(|v| CPP_CLASS_TEST_DIR.is_match(v)))
    {
        "tests"
    } else if (DOCS_NAME.is_match(name) || LICENSE_VARIANT_NAME.is_match(name))
        && !NOT_DOCS_NAME.is_match(name)
        && !REQUIREMENTS_PATH.is_match(path)
    {
        "docs"
    } else {
        "code"
    }
}
