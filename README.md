# Cadre

_One workspace. Many agents._

Cadre는 [T3 Code 소스](https://github.com/pingdotgg/t3code/commit/3fc615daecbedb84bcbef4a6ab160b898cefd544)를 기반으로 한 **비공식 포크**입니다. T3 Tools, Inc.와 제휴 관계가 없으며 해당 회사의 보증이나 유지보수를 받지 않습니다. 원본의 [MIT 라이선스](./LICENSE)와 [상표 정책](./TRADEMARK.md)을 보존합니다.

## 데스크톱

폴더를 프로젝트로 열고 프로젝트별 대화에서 에이전트를 선택합니다. Git 작업, 터미널, 파일, 브라우저는 같은 프로젝트에서 사용할 수 있습니다. 첫 빌드의 검증 대상은 Apple Silicon Mac입니다.

- Electron 앱 ID는 `com.oxxultus.cadre`, 앱 링크는 `cadre://`, 기본 서버 포트는 `4773`입니다.
- 기본 경로는 `~/.cadre`입니다. 앱 데이터는 `userdata/`, 대화 DB는 `userdata/statev2.sqlite`에 저장됩니다. 다른 경로는 `CADRE_HOME`으로 지정합니다.
- 데스크톱 앱은 첫 실행 시 번들 CLI를 `~/.cadre/bin/cadre`에 연결합니다. 기존 명령이 있으면 직접 확인 후 설정에서 관리하세요.
- 기존 T3 프로필과 [이전 Rust 구현](https://github.com/oxxultus/ox-cadre/tree/archive/cadre-rust)의 `cadre.db`는 자동 이관하지 않습니다. 원본과 같은 프로젝트를 열면 디스크의 파일과 Git 상태는 공유합니다.
- 비공개 소스 빌드입니다. 업데이트는 아래 순서로 다시 빌드합니다. 원본 배포 채널, 호스팅, 모바일 앱, 원격 설치용 바이너리는 이 빌드의 배포 대상에서 제외합니다.

## macOS 빌드

Node.js 26.15.1, pnpm 12.26.0, Xcode Command Line Tools가 필요합니다.

```sh
pnpm install --frozen-lockfile
pnpm run build:desktop
pnpm run dist:desktop:artifact --platform mac --target dir --arch arm64 --skip-build --output-dir "$PWD/release/cadre-desktop"
open "release/cadre-desktop/mac-arm64/Cadre.app"
```

## 원본 변경 반영

`origin`은 비공개 저장소 `oxxultus/ox-cadre`입니다. 새 클론에서는 최초 한 번 원본을 읽기 전용 원격으로 등록합니다.

```sh
git remote add -t main --no-tags upstream https://github.com/pingdotgg/t3code.git
git remote set-url --push upstream DISABLED
git fetch upstream main
```

별도 브랜치에서 `git merge --no-ff --no-commit upstream/main`으로 검토합니다. `.github/upstream-workflows/`에 보관한 원본 배포 작업이 다시 활성화되지 않았는지 확인하고, 프로필 경로·앱 ID·CLI·업데이트 주소와 번역을 점검한 뒤 병합합니다. 내부 패키지명과 프로토콜에는 호환성을 위해 원본 식별자가 남아 있습니다.

[개발 문서](./docs/operations/00_development.md)와 하위 프로젝트의 문서는 원본 기준입니다.
