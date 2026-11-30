# 강의 녹음 원문 전사 (GitHub Actions)

이 폴더는 한국어 M4A 강의 녹음의 **원문 전사만** 수행합니다.

- 모델: faster-whisper `large-v3-turbo`
- 실행 환경: GitHub Actions Ubuntu CPU runner
- 언어: Korean (`ko`)
- 결과: 파일별 TXT / SRT / JSON 및 요일별 배치 TXT
- 전사 단계에서는 요약, 문장 교정, 보안 분야 분류를 하지 않습니다.

## 입력 파일 배치

M4A 파일을 다음 위치에 넣으세요.

```text
lecture_asr/recordings/
├── 녹음 (3).m4a
├── 녹음 (4).m4a
├── 녹음 (5).m4a
├── 녹음 (6).m4a
├── 녹음 (7).m4a
├── 녹음 (8).m4a
├── 녹음 (9).m4a
├── 녹음 (10).m4a
├── 녹음 (11).m4a
├── 녹음 (12).m4a
├── 녹음 (13).m4a
├── 녹음 (14).m4a
├── 녹음 (15).m4a
```

이 브랜치는 Git LFS를 사용하도록 설정되어 있습니다. WSL2에서:

```bash
git lfs install
git lfs track "lecture_asr/recordings/*.m4a"
mkdir -p lecture_asr/recordings
cp "/path/to/녹음"*.m4a lecture_asr/recordings/
git add .gitattributes lecture_asr/recordings
git commit -m "Add lecture audio for transcription"
git push origin asr/lecture-transcription
```

저장소에 녹음 파일을 push하면 해당 파일이 포함된 배치의 GitHub Actions 작업이 자동 실행됩니다. Actions → Lecture audio transcription에서 진행 상태를 확인할 수 있습니다.

## 파일별 날짜 그룹

- 화요일: 녹음 (3), (4), (7), (11), (14)
- 수요일: 녹음 (5), (6), (8), (9), (12), (13), (15)
- 목요일: 녹음 (10)

## 출력

각 배치의 Actions artifact에 다음 파일이 생성됩니다.

- `녹음 (N).txt`: 타임스탬프가 포함된 원문 전사
- `녹음 (N).srt`: 자막
- `녹음 (N).json`: 구간별 전사 및 시간 정보
- `화요일_원문전사.txt` 등: 배치에 포함된 파일의 통합 원문

자동 음성 인식 결과이므로 기술 약어·고유명사는 오인식될 수 있습니다. 전사 파일은 원문 보존 목적으로 생성하며 임의로 문장을 보충하지 않습니다.
