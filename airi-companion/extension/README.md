# AIRI Companion Bridge (Chrome / Edge MV3 Extension)

로컬 `AIRI Companion` (`ws://127.0.0.1:9935/ingest`)과 직접 연결해 **100% `<video>` 크롭 프레임(1024px)**, 정확한 재생 시각(`currentTime`), YouTube DOM 자막/라이브 채팅, 광고·홈 화면 차단을 전송하는 경량 확장 프로그램입니다.

## 설치 및 1회 연결 방법

1. Chrome(`chrome://extensions`) 또는 Edge(`edge://extensions`)에서 **개발자 모드**를 켭니다.
2. **압축해제된 확장 프로그램을 로드합니다**를 눌러 이 `extension/` 폴더를 선택합니다.
3. AIRI Companion 앱 → **설정** → **브라우저 확장 브리지 토큰 복사**를 클릭합니다.
4. YouTube 영상 탭에서 확장 아이콘을 열고 토큰을 1회 붙여넣은 뒤 **현재 유튜브 탭 연결**을 누릅니다.

- 확장이 연결되면 AIRI 호스트는 기존 OS GDI 캡처와 상시 로컬 Whisper를 자동으로 중단(상호 배타 입력)해 메모리와 CPU를 절감합니다.
- YouTube 자막이 켜져 있으면 로컬 Whisper를 전혀 로드하지 않으며(RAM 0 MB), 자막이 10초 이상 없는 라이브 방송일 때만 설정된 ASR 폴백(기본: `gpt-4o-mini-transcribe` 클라우드 전사)이 자동 작동합니다.
