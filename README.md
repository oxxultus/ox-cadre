<p align="center">
  <img src="./docs/product/icon.png" width="104" height="104" alt="Cadre" />
</p>
<h1 align="center">Cadre</h1>
<p align="center"><strong>한 프로젝트에서 여러 코딩 에이전트와 함께 개발하세요.</strong></p>
<p align="center">
  <a href="https://github.com/oxxultus/ox-cadre/releases/latest/download/Cadre-mac-arm64.zip"><strong>Mac용 다운로드 · Apple Silicon</strong></a> ·
  <a href="https://oxxultus.github.io/ox-cadre/">화면 둘러보기</a> ·
  <a href="https://github.com/oxxultus/ox-cadre/releases/latest">릴리스 노트와 체크섬</a>
</p>

Cadre는 코딩 에이전트와의 대화, 파일, Git 변경 사항, 터미널과 브라우저를 한 창에 모은 Mac 앱입니다. 기존 프로젝트 폴더를 열고 Codex와 Claude Code에 작업을 나눠 맡기세요. Mac 앱에 Rust 서버가 들어 있어 별도 서버 설치 없이 시작할 수 있습니다.

[![Cadre 워크플로 편집기에서 병렬 검토 결과를 모아 출시 승인을 받는 예시](./docs/product/workflow.png)](https://oxxultus.github.io/ox-cadre/#tour)

## 설치와 업데이트

- **처음 설치할 때** · [Apple Silicon Mac용 ZIP](https://github.com/oxxultus/ox-cadre/releases/latest/download/Cadre-mac-arm64.zip)을 풀고 `Cadre.app`을 응용 프로그램 폴더로 옮겨 실행하세요.
- **업데이트할 때** · Mac 메뉴 막대에서 **Cadre → 업데이트 확인…**을 선택하세요. 새 버전이 있으면 사이드바 하단에도 버튼이 나타납니다. 설치 전 진행 중인 작업을 마치고 필요한 브라우저 탭을 저장하세요.
- **모바일에서 연결할 때** · [모바일 앱](./cadre-mobile)은 소스에서 따로 빌드합니다. Mac의 **설정 → 휴대폰 연결 및 공유**에서 QR 코드를 만들고 스캔하세요. Tailscale 주소를 쓰면 두 기기 모두 같은 Tailscale 네트워크에 연결해야 합니다.

## 첫 작업 시작하기

1. **설정 → 프로바이더**에서 사용할 에이전트를 연결하세요. 각 프로바이더의 계정과 사용 요금은 별도로 관리됩니다.
2. **프로젝트 추가 → 로컬 폴더**에서 작업할 폴더를 선택하세요. 프로젝트에 연결한 기존 파일과 Git 상태를 그대로 사용합니다.
3. **새 채팅**에서 모델을 선택하고 아래처럼 요청해 보세요.

> 로그인 처리와 테스트 코드를 나눠 병렬로 검토해 줘. 파일을 수정하기 전에 누락된 테스트와 근거를 먼저 알려줘.

| 하려는 일            | 사용 방법                                                                                                                                              |
| -------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------ |
| 작업 중 요청 변경    | 진행 중인 대화에서 방향을 조정하거나 다음 메시지를 대기열에 넣습니다.                                                                                  |
| 프로젝트별 도구 할당 | **도구**에서 프로젝트와 기본 에이전트를 선택하고 필요한 스킬·플러그인·MCP 서버에 예외를 지정합니다. 프로바이더 전용 도구와 로그인은 공유되지 않습니다. |
| 변경 사항 검토       | 우측 패널에서 파일 비교, 터미널, 브라우저 또는 연결한 저장소의 PR을 엽니다.                                                                            |
| 반복 작업 자동화     | **워크플로**에서 단계별 모델, 병렬 실행, 승인 조건과 재시도를 지정합니다.                                                                              |

### 프로젝트 설정 파일

0.1.66부터 기존 프로젝트와 새 프로젝트 모두 폴더 최상위의 [`cadre.json`](docs/user/cadre-json.md)을 읽습니다. 기존 `t3.json`만 있다면 내용을 `cadre.json`으로 복사하고 [스키마 주소](https://oxxultus.github.io/ox-cadre/schema/cadre.json)를 바꾸세요. T3 Code를 함께 쓴다면 원래 파일을 남겨두세요. 설정 파일이 없어도 새 채팅을 시작할 수 있습니다.

## 첫 워크플로 실행하기

모델을 호출하거나 프로젝트 파일을 수정하지 않고 승인 흐름을 확인해 보세요.

1. **워크플로 → 새 워크플로**에서 이름과 프로젝트를 입력하고 실행 조건을 **수동**으로 둡니다.
2. 첫 단계를 **승인**으로 바꾸고 “검토를 마쳤나요?”를 입력합니다. 선택지는 **승인**과 **거절**로 둡니다.
3. **단계 추가 → 결과 메모**에서 “검토 완료”를 입력합니다. 첫 단계에서 **승인**을 선택한 경우에만 실행되도록 조건을 확인합니다.
4. **저장 → 실행**을 누르고 질문에 답합니다. 승인하면 메모가 남고 거절하면 메모 단계를 건너뜁니다.

[승인 대기 화면](./docs/product/review.png) · [실행 결과 화면](./docs/product/complete.png)

휴대폰에서 승인하려면 Mac에서 Cadre를 실행해 두세요. 같은 폴더에서 병렬로 실행할 때는 두 에이전트가 같은 파일을 동시에 수정하지 않도록 단계 순서를 지정하세요.

## 문서

- [데스크톱과 Rust 서버 설정](./docs/user/cadre-server.md) · [모바일 연결](./docs/user/cadre-server.md#모바일-앱과-cadre-connect) · [프로젝트 설정](./docs/user/project-settings.md)
- [프로젝트별 MCP 연결](./docs/user/cadre-server.md#프로젝트별-mcp-연결) · [커스텀 플러그인 예제](./examples/cadre-plugin) · [권한 모드](./docs/user/permission-modes.md)
- [개인정보 처리](./docs/user/cadre-privacy.md) · [소스 빌드와 배포](./docs/operations/cadre-build.md) · [Expo](./cadre-mobile/expo/README.md) · [Nitro](./cadre-mobile/nitro/README.md)

Cadre는 [T3 Code 소스](https://github.com/pingdotgg/t3code/commit/3fc615daecbedb84bcbef4a6ab160b898cefd544)를 기반으로 한 **비공식 포크**입니다. T3 Tools, Inc.와 제휴 관계가 없으며 해당 회사의 보증이나 유지보수를 받지 않습니다. 원본의 [MIT 라이선스](./LICENSE)와 [상표 정책](./TRADEMARK.md)을 보존합니다.
