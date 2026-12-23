# AIRI agent runtime · 독립 참조 구현

[설계와 기존 앱 전환 계획](../../docs/agent-runtime/README.md) · [실험 결과](../../docs/agent-runtime/evaluation.ko.md)

Tauri 앱에 연결하기 전에 메모리 경계와 도구 실행 조건을 검증하는 작은 Rust 라이브러리다. 기존 앱의 실행 경로를 수정하지 않는다. Rust가 권한과 상태를 관리하고, 실험용 Python 어댑터가 로컬 모델 요청과 응답을 변환한다. Python은 앱의 필수 의존성이 아니다.

## 구조

| 파일 | 역할 |
|---|---|
| [src/lib.rs](src/lib.rs) | `Turn`이 모델의 답변, 관찰 기록, 도구 요청을 받는다. 완료·취소·예산·중복과 역할별 출력 형식을 검사한다 |
| [src/session.rs](src/session.rs) | 입력별 세대, 캡처 순번, 해석 순번, 대기·공백, 질문 기준 스냅샷을 유지한다 |
| [src/tools.rs](src/tools.rs) | 등록된 설명과 필드로 직접·지연 명세를 생성한다. 실행 직전 노출 범위와 인자를 다시 확인한다 |
| [tests/contracts.rs](tests/contracts.rs) | 모델 없이 순서 역전, 취소, 권한, 등록 해제, 중복 제출 등을 검증한다 |
| [examples/fixture_host.rs](examples/fixture_host.rs) | 합성 자료만 사용하는 테스트용 JSON 줄 단위 프로세스. 실제 PC 조작과 외부 조회는 없다 |
| [examples/probe.py](examples/probe.py) | 이미 실행 중인 로컬 llama.cpp의 응답을 위 테스트 호스트로 넘기고 요청별 결과를 출력한다 |

## 실행 방법

Windows의 Visual Studio x64 개발 셸과 Rust 도구 체인을 기준으로 한다. 이 디렉터리에서 실행한다.

```powershell
cargo test --locked --all-targets
cargo build --locked --example fixture_host
```

로컬 모델 실험은 첫 번째 단계에서 서버 포트와 슬롯 설정을 확인한다. 서버 프로세스를 직접 시작하거나 중단하지 않는 스크립트다. 다른 작업 중인 서버와 캐시를 공유하지 않도록 독립 포트가 적합하다.

```powershell
$target = (cargo metadata --no-deps --format-version 1 | ConvertFrom-Json).target_directory
$fixture = Join-Path $target 'debug/examples/fixture_host.exe'
$port = 18091
python -X utf8 examples/probe.py --host-binary $fixture --port $port --recommended
python -X utf8 examples/probe.py --host-binary $fixture --port $port
python -X utf8 examples/probe.py --host-binary $fixture --port $port --deferred-first
python -X utf8 examples/probe.py --host-binary $fixture --port $port --structured
python -X utf8 examples/probe.py --host-binary $fixture --port $port --structured --deferred-first
python -X utf8 examples/probe.py --host-binary $fixture --port $port --hybrid --score-only
python -X utf8 examples/probe.py --host-binary $fixture --port $port --crosscheck
```

실험은 `127.0.0.1`의 지정한 포트만 사용한다. 비교 시에는 같은 설정에서 각 노출 순서를 바꿔 반복하고 모델 빌드, 슬롯 크기, 최초 캐시 상태를 함께 기록한다. 입력은 합성 대화와 두 개의 점수 필드다. 고정 자료가 질의마다 동일한 답을 주므로 검색어의 품질과 실서비스 정확도는 이 시험으로 판정할 수 없다.

- `--recommended`는 관찰 기록의 구조와 원본 필드를 검사하고, 응대에 일반적인 작업 지침과 직접 노출한 도구를 사용한다. 합성 16건과 점수 전환 1건을 재생한다.
- 기본 모드는 모델의 네이티브 함수 호출을 쓴다. 순서 옵션은 직접 노출과 지연 공개의 시험 순서를 바꾼다.
- `--structured`는 두 역할 모두 JSON 출력을 요구하는 비교 조건이다. 응대 선택지는 현재 역할에 노출된 도구와 답변 필드로 생성한다. 첫 결과를 정답으로 지정하지 않는다.
- `--hybrid`는 관찰자의 자료와 출력 구조만 제한한다. 제공한 구조화 필드와 값이 일치하는 변경만 반영한다. 응대자는 네이티브 도구를 사용한다.
- `--score-only`는 두 점수 사이의 질문을 재생한다. 질문을 시작한 뒤 두 번째 관찰을 먼저 저장하고, 이전 질문과 새 질문의 답을 확인한다.
- `--crosscheck`는 첫 8개 사례와 추가 8개 사례에서 대화의 일반적인 작업 지침을 변경해 비교한다. 예상 도구명은 모델 요청에 쓰이지 않는다.

## 라이브러리 사용 경계

상위 실행기에서 `Session`과 `Registry`를 관리한다. `reset_source`로 출처를 열고 캡처 성공 시 `capture`가 발급한 순번으로 `observe`를 만든다. `dialogue` 생성은 이전 대화만 취소한다. 모델 대기 중 세션 잠금을 잡지 않는다. 결과를 받으면 `advance`로 보내고 `Step::Result`라면 다음 호출에 반영한다. 도구 해제 시 기존 명세에 기대고 있는 턴은 보수적으로 무효화된다.

실험용 등록부의 핸들러는 신뢰된 코드가 제공하는 동기식 읽기 함수다. 네트워크·장치 I/O를 이 함수에서 대기하면 안 된다. 실제 앱은 외부 실행을 별도 작업으로 넘기고 완료 시점에 다시 유효성을 검사해야 한다. 이 모듈에는 비신뢰 플러그인을 격리하는 기능이 없다. 변경 도구는 `ApprovalRequired`만 반환하며 승인·실행기는 연결하지 않았다.

메모리는 프로세스 안에서만 유지한다. 한 턴은 하나의 출처를 읽고, 변경 이력은 테스트를 위해 복사한다. 무제한 세션이나 실사용 기록 보관에는 적합하지 않다. 실제 통합 전에는 디스크 저장, 조회 범위와 메모리 한도, 삭제 전파, 여러 출처 간 근거 연결과 승인 수명을 구현해야 한다.
