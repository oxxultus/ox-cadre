# T3 Code 구조와 Cadre의 확장 방식

분석 기준은 [pingdotgg/t3code의 71b997f](https://github.com/pingdotgg/t3code/tree/71b997f7c1fa2be6caf7926bf6e8dd5507e83615)이다. 공개 소스와 문서를 읽었다. 설치된 T3 Code의 실행 파일과 사용자 데이터는 사용하지 않았다.

## 결정

- 현재 목표인 프로젝트별 대화, 작업 폴더 배정, PR·이슈 연결은 Cadre의 Electron + Rust 구조에서 구현한다. 기존 대화와 CLI, 프로바이더 설정을 유지할 수 있다.
- 평소 쓰는 T3의 원격 환경, 모바일, 체크포인트, 다중 저장소와 worktree 자동화까지 한꺼번에 맞추는 것이 우선이면 별도 포크를 권한다. 이때 기반 서버는 TypeScript/Effect로 유지하고, 측정으로 병목이 확인된 작업만 Rust 프로세스로 분리한다. 두 서버가 같은 대화와 터미널을 동시에 관리하면 복구와 취소의 책임이 불분명해진다.

## 소스에서 확인한 경계

| 영역 | T3 Code | Cadre의 선택 |
| --- | --- | --- |
| 실행 | [클라이언트와 환경 서버](https://github.com/pingdotgg/t3code/blob/71b997f7c1fa2be6caf7926bf6e8dd5507e83615/docs/internals/01_architecture.md). Electron 데스크톱에 서버를 포함하며 웹·모바일도 계약에 따라 같은 환경에 접속할 수 있다. | Electron과 CLI가 로컬 소켓으로 `cadred`를 호출한다. GitHub CLI는 Electron 메인에서 호출한다. |
| 대화 | [프로젝트와 스레드](https://github.com/pingdotgg/t3code/blob/71b997f7c1fa2be6caf7926bf6e8dd5507e83615/docs/internals/00_glossary.md). 스레드는 저장되는 대화이고 worktree는 선택 가능한 별도 체크아웃이다. | 프로젝트에 대화를 귀속하고 표시 그룹 및 작업 폴더를 별도로 관리한다. |
| 저장소 | [여러 저장소를 포함한 프로젝트](https://github.com/pingdotgg/t3code/blob/71b997f7c1fa2be6caf7926bf6e8dd5507e83615/docs/user/multi-repo-projects.md). 하위 저장소 발견, 외부 폴더 등록, 저장소별 worktree 준비를 지원한다. | 프로젝트에 여러 폴더를 등록하되 대화당 한 폴더에서 실행한다. 이미 만든 worktree를 선택할 수 있다. 자동 생성과 여러 저장소 동시 수정은 미지원이다. |
| 연결 항목 | [스레드 패널](https://github.com/pingdotgg/t3code/blob/71b997f7c1fa2be6caf7926bf6e8dd5507e83615/apps/web/src/components/pullRequest/ThreadPullRequestsPanel.tsx)과 [PR 저장 키](https://github.com/pingdotgg/t3code/blob/71b997f7c1fa2be6caf7926bf6e8dd5507e83615/apps/server/src/persistence/Migrations/050_ProjectionThreadPullRequests.ts). 대화·호스트·저장소·번호로 연결을 구분한다. | GitHub.com에 한정해 대화별로 저장소·종류·번호·제목을 보관한다. 본문과 검사 결과는 열 때 조회한다. |
| 작업 복구 | [오케스트레이터](https://github.com/pingdotgg/t3code/tree/71b997f7c1fa2be6caf7926bf6e8dd5507e83615/apps/server/src/orchestration-v2)에서 명령을 이벤트로 결정하고 SQLite에 상태와 실행 대기 작업을 함께 기록한다. 별도 작업자가 외부 실행을 처리한다. | 첫 메시지와 폴더·연결 정보를 한 트랜잭션에 쓴다. 중단된 호출은 자동 재실행하지 않는다. 향후 원격 작업을 도입하면 요청 중복 방지와 실행 복구를 우선 설계한다. |

## 포크를 선택할 경우

1. 별도 저장소에 기준 커밋과 원본 추적용 `upstream`을 둔다. [MIT 원문](https://github.com/pingdotgg/t3code/blob/71b997f7c1fa2be6caf7926bf6e8dd5507e83615/LICENSE)과 저작권 표시를 보존하고 [브랜드 지침](https://github.com/pingdotgg/t3code/blob/71b997f7c1fa2be6caf7926bf6e8dd5507e83615/TRADEMARK.md)에 따라 자체 이름·아이콘을 사용하고 비공식 프로젝트임을 명시한다.
2. 앱 ID, CLI 이름, URL 스킴, 데이터 경로, 키체인, 서명, 업데이트 채널을 분리한다. 기존 T3와 Cadre DB를 직접 열지 않고 빈 프로필에서 두 앱의 동시 실행을 검증한다.
3. 프로젝트 그룹과 에이전트별 스킬·MCP 정책을 서버 계약과 설정 계층에 추가한다. 화면만 바꾸면 다른 클라이언트나 직접 RPC 호출에서 설정이 누락될 수 있다.
4. 원격 연결·로그인·배포는 서비스별로 검증한다. 소스 라이선스로 호스팅 서비스 계정이나 배포 키를 제공받는 것은 아니다.
