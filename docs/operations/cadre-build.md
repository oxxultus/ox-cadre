# Cadre 빌드와 배포

[사용자 안내](../../README.md) · [서버 설정](../user/cadre-server.md)

## 프로젝트 구조

| 경로                                 | 역할                                                         |
| ------------------------------------ | ------------------------------------------------------------ |
| [cadre-desktop](../../cadre-desktop) | Electron 셸(`electron/`)과 공용 웹 화면(`web/`)              |
| [cadre-mobile](../../cadre-mobile)   | Expo 앱(`expo/`)과 Nitro 앱(`nitro/`)                        |
| [cadre-server](../../cadre-server)   | 데스크톱 앱에 내장하는 Rust 서버와 같은 실행 파일을 쓰는 CLI |
| [apps](../../apps)                   | 문서와 마케팅 사이트                                         |
| [packages](../../packages)           | 통신 규약, 클라이언트 런타임, 프로바이더 등 공용 패키지      |

의존성 설치와 아래 명령은 저장소 루트에서 실행합니다.

## 배포 전 검증

의존성을 설치한 뒤 저장소 루트에서 실행합니다.

```sh
vp run test:cadre
vp run check:changed
```

첫 명령은 임시 Cadre 홈에서 Rust 단위 테스트를 실행하고, 서버를 빌드한 뒤 해당 실행 파일로 클라이언트 연동을 검사합니다. `CARGO_TARGET_DIR`을 지정한 경우에도 같은 빌드 경로를 사용합니다. macOS에서 별도 키체인 생성을 요청받지 않도록 사용자 `HOME`은 바꾸지 않습니다.

두 번째 명령은 변경 범위의 정적 검사와 관련 테스트를 실행합니다. 이 명령만 실행하면 `CADRE_RUST_SERVER_BIN`이 없는 환경에서 서버 연동 검사를 건너뛸 수 있습니다. 이전 배포와 비교할 때는 `vp run check:changed <이전 태그>`를 사용합니다.

Rust 서버를 수정했다면 테스트 코드까지 포함해 포맷과 Clippy 경고를 확인합니다.

```sh
cargo fmt --manifest-path cadre-server/Cargo.toml --check
cargo clippy --locked --manifest-path cadre-server/Cargo.toml --bin cadre-server --tests -- -D warnings
```

## 데스크톱 빌드

Node.js 26.15.1, pnpm 12.26.0, 안정판 Rust와 Xcode Command Line Tools가 필요합니다.

```sh
pnpm install --frozen-lockfile
pnpm run dist:desktop:artifact --platform mac --target dir --arch arm64 --output-dir "$PWD/release/cadre-rust-desktop"
open "$PWD/release/cadre-rust-desktop/mac-arm64/Cadre.app"
```

위 명령은 Apple Silicon용입니다. Linux와 Windows에서는 각각 `--platform linux`와 `--platform win`을 사용하고 대상에 따라 `--arch x64` 또는 `--arch arm64`를 지정합니다. 패키징은 Cargo로 서버를 빌드하고 실행 파일의 형식과 아키텍처를 검사합니다. 다른 아키텍처를 빌드할 때는 해당 Rust 타깃이 필요합니다. `--skip-build`는 이미 빌드한 데스크톱·웹과 Cargo의 릴리스 바이너리를 사용합니다. `CADRE_BUNDLED_RUST_SERVER`로 별도 실행 파일의 절대 경로를 지정할 수 있습니다.

데스크톱 앱에 Rust 서버 실행 파일이 함께 들어갑니다. Electron이 서버를 자식 프로세스로 시작하고 관리합니다. 모바일 앱은 실행 중인 데스크톱에 직접 연결하며, 별도의 서버 설치는 필요 없습니다. 화면 없는 호스트에서는 같은 실행 파일을 CLI로 실행할 수 있습니다.

## Apple Silicon 업데이트 배포

기능을 커밋한 다음, 공개할 버전으로 패키지와 Rust 서버를 함께 맞춥니다. 정식 릴리스에는 `vX.Y.Z` 형식의 태그를 한 개만 붙입니다. 로컬 빌드 번호마다 공개 태그를 만들 필요는 없습니다.

1. `node scripts/update-release-package-versions.ts X.Y.Z`로 서버, 웹, Electron, 계약 패키지의 버전을 변경합니다. `cadre-server/Cargo.toml`의 `[package]` 버전을 맞추고 `cargo check --manifest-path cadre-server/Cargo.toml`로 잠금 파일을 갱신합니다.
2. [배포 전 검증](#배포-전-검증)을 마치고, 임시 `CADRE_HOME`에서 빌드를 확인합니다. 버전과 문서, 잠금 파일을 커밋합니다.
3. `CADRE_DESKTOP_UPDATE_REPOSITORY=oxxultus/ox-cadre`를 설정하고 위 빌드 명령에 `--build-version X.Y.Z`를 추가합니다. 서명한 앱을 Apple 공증에 제출하고 승인 후 티켓을 앱에 부착합니다.
4. 아래 명령으로 새 디렉터리에 배포 파일을 만듭니다. 스크립트가 서명, 공증 티켓, 아키텍처, 저장소, 앱과 내장 서버의 버전 일치를 검사합니다.

```sh
bash scripts/cadre-mac-release.sh /path/to/Cadre.app /path/to/release
```

5. 최종 ZIP을 풀어 별도 프로필로 확인합니다. 태그를 `origin`에 푸시하고 GitHub Releases 초안에 `Cadre-mac-arm64.zip`, `latest-mac.yml`, `SHA256SUMS`를 함께 올립니다. ZIP을 다시 만들면 메타데이터와 체크섬도 새로 만들어야 합니다.
6. 자산 이름, 해시, 태그와 커밋이 맞는지 확인한 뒤 정식 릴리스로 게시합니다. 이전 Mac 버전에서 업데이트를 확인하고, 최신 릴리스 주소의 ZIP과 메타데이터가 같은 버전인지 확인합니다.

제품 소개 페이지의 소스는 [docs/product](../product)입니다. 이 폴더만 `gh-pages` 브랜치의 루트에 배포합니다. 원본 프로젝트의 배포 워크플로는 활성화하지 않습니다.

## Rust 변경 통계 비교

개발 서버에서만 같은 Git 출력을 TypeScript와 Rust로 해석합니다. Git 명령은 한 번 실행하며 화면에는 기존 결과를 반환합니다. Rust 도우미는 배포 앱에 포함되지 않습니다.

```sh
cargo build --release --locked --manifest-path native/review-numstat/Cargo.toml
CADRE_REVIEW_NUMSTAT_HELPER="$PWD/native/review-numstat/target/release/cadre-review-numstat" \
  pnpm run dev --home-dir "$(mktemp -d)"
```

신뢰하는 로컬 빌드의 절대 경로를 지정하고 테스트 프로젝트에서 변경 사항을 엽니다. 파일 경로와 Git 객체 ID가 일회용 프로세스의 표준 입력으로 전달됩니다. 서버 추적에서 `parseNumstat`은 기존 처리 시간, `rustNumstat`은 프로세스 실행과 결과 변환을 포함한 시간, `review.rustMicros`는 Rust 내부 해석 시간입니다. `review.comparison`이 불일치나 오류를 기록하면 해당 서버에서 비교를 중단합니다. 환경 변수를 빼고 실행하면 기존 경로만 사용합니다.

## 원본 변경 반영

`origin`은 [oxxultus/ox-cadre](https://github.com/oxxultus/ox-cadre)입니다. 새 클론에서는 최초 한 번 원본을 읽기 전용 원격으로 등록합니다.

```sh
git remote add -t main --no-tags upstream https://github.com/pingdotgg/t3code.git
git remote set-url --push upstream DISABLED
git fetch upstream main
```

별도 브랜치에서 `git merge --no-ff --no-commit upstream/main`으로 검토합니다. `.github/upstream-workflows/`에 보관한 원본 배포 작업이 다시 활성화되지 않았는지 확인하고, 프로필 경로·앱 ID·CLI·업데이트 주소와 번역을 점검한 뒤 병합합니다. 내부 패키지명과 프로토콜에는 호환성을 위해 원본 식별자가 남아 있습니다.

[개발 문서](../../docs/operations/00_development.md)와 하위 프로젝트의 문서는 원본 기준입니다.
