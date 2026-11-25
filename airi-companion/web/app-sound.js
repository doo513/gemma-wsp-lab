import { mediaNow } from './media-time.mjs'

export class AppSound {
  constructor(invoke, refresh) {
    this.invoke = invoke
    this.refresh = refresh
    this.sources = []
    this.language = 'auto'
    this.starting = false
    this.source = null
    this.transition = Promise.resolve()
    this.transcriptionStarting = null
    this.recent = []
    this.status = '꺼짐'
    this.transcriptStatus = ''
    this.lastTranscript = ''
    this.dialogue = []
    this.mode = 'off'
    this.whisperEnabled = false
    this.liveAudioSeq = 0
    this.liveAudioEnabled = true
    this.liveStatus = null
    this.sceneCutAt = 0
    this.includeReplyAudio = false
    this.lastSentAudioAt = 0
    this.lastSentDurationMs = 0
    this.liveTimer = null
    this.statusTimer = null
  }

  markSceneCut(at = mediaNow()) {
    this.sceneCutAt = Math.max(this.sceneCutAt, at)
  }

  async pullLiveAudio({ maxMs = 4500, sinceMs = 0, forceMusic = false, untilMs = null } = {}) {
    if (!this.token || !this.liveAudioEnabled) return null
    try {
      return await this.invoke('pull_live_audio', {
        token: this.token,
        maxMs,
        sinceMs,
        sceneCutMs: this.sceneCutAt,
        forceMusic,
        untilMs,
      })
    } catch {
      return null
    }
  }

  async recentLiveAudio(maxMs = 3800, sinceMs = 0) {
    if (!this.token || !this.liveAudioEnabled) return null
    try {
      return await this.invoke('recent_live_audio', { token: this.token, maxMs, sinceMs })
    } catch {
      return null
    }
  }

  mutate(command, args) {
    const next = this.transition.then(() => this.invoke(command, args))
    this.transition = next.catch(() => {})
    return next
  }

  async start(source, { enableWhisper = false, record = null } = {}) {
    if (this.token) return
    const isSystem = source?.scope === 'system' && source.window === 0 && source.pid === 0
    const isApp = source?.scope === 'app' && source.window > 0 && source.pid > 0
    if (!isSystem && !isApp) throw Error('소리를 공유할 대상을 선택해 주세요.')
    const token = crypto.randomUUID()
    this.token = token
    this.source = { ...source }
    this.starting = true
    this.whisperEnabled = Boolean(enableWhisper)
    this.liveAudioEnabled = !this.whisperEnabled
    this.mode = isSystem ? 'system' : 'app'
    this.status = isSystem ? 'PC 오디오 직결 준비 중' : '앱 오디오 직결 준비 중'
    this.refresh()
    try {
      if (record) await record.ready.catch(() => {})
      if (this.token !== token) return
      await this.mutate('start_app_audio', {
        token,
        window: source.window,
        pid: source.pid,
        scope: source.scope,
        language: this.language,
        enableWhisper: this.whisperEnabled,
        ...(record ? { recordId: record.id } : {}),
      })
      if (this.token !== token) return
      this.starting = false
      this.liveAudioSeq = 0
      this.status = isSystem ? 'PC 전체 소리 직결 · 대기' : '앱 소리 직결 · 대기'
      this.transcriptStatus = this.whisperEnabled ? 'Whisper 기록 켜짐' : 'E4B 네이티브 오디오 직결 (Whisper OFF)'
      this.refresh()

      const pollLiveAudio = async () => {
        if (this.token !== token) return
        if (this.liveAudioEnabled) {
          try {
            const clip = await this.invoke('take_live_audio', { token, sinceSeq: this.liveAudioSeq })
            if (this.token !== token) return
            if (clip?.wavBase64 && clip.seq > this.liveAudioSeq) {
              this.liveAudioSeq = clip.seq
              this.onCompletedClip?.(clip)
            }
          } catch {}
        }
        if (this.token === token) this.liveTimer = setTimeout(pollLiveAudio, 220)
      }
      void pollLiveAudio()

      const pollStatus = async () => {
        if (this.token !== token) return
        try {
          const st = await this.invoke('live_audio_status', { token })
          if (this.token !== token) return
          if (st?.active === false) {
            const sample = await this.invoke('take_app_audio', { token })
            if (this.token === token) await this.stop(sample?.error || '소리 공유가 종료됐습니다.')
            return
          }
          if (st) {
            this.liveStatus = st
            const scope = this.mode === 'system' ? 'PC 전체 소리' : '선택 앱 소리'
            const kindLabel = {
              speech: `말소리 감지 (RMS ${st.lastRms})`,
              music: `음악·멜로디 감지 (RMS ${st.lastRms})`,
              sfx: `효과음 감지 (RMS ${st.lastRms})`,
              ambient: '잔잔한 배경음',
              silent: st.receivingAudio ? '패킷 수신 · 무음' : '오디오 패킷 대기',
            }[st.kind] || (st.receivingAudio ? '수신 대기' : '무음')
            const sentNote = this.lastSentAudioAt && mediaNow() - this.lastSentAudioAt < 30000
              ? ` · 최근 관찰 모델 해석 완료 ${(this.lastSentDurationMs / 1000).toFixed(1)}초`
              : ''
            this.status = `${scope} · ${kindLabel}${sentNote}`
            this.refresh()
          }
        } catch {}
        if (this.token === token) this.statusTimer = setTimeout(pollStatus, 700)
      }
      void pollStatus()

      if (this.whisperEnabled) this.pollTranscription(token)
    } catch (e) {
      if (this.token === token) await this.stop(String(e))
    }
  }

  pollTranscription(token) {
    let cursor = 0
    const refresh = async () => {
      if (this.token !== token) return
      try {
        const snapshot = await this.invoke('app_transcript', { token, at: mediaNow(), flush: false, since: cursor })
        if (this.token !== token) return
        this.transcriptStatus = snapshot.status
        cursor = snapshot.cursor ?? cursor
        this.dialogue = snapshot.records
        this.onCompleted?.(snapshot.completed || [])
        const line = snapshot.records.at(-1)
        this.lastTranscript = line ? [line.language, line.text].filter(Boolean).join(' · ') : ''
      } catch (error) {
        if (this.token !== token) return
        this.transcriptStatus = String(error)
      }
      this.refresh()
      if (this.token === token) this.transcriptTimer = setTimeout(refresh, 650)
    }
    void refresh()
  }

  async enableTranscription(token = this.token) {
    if (!token || this.token !== token) return false
    if (this.whisperEnabled) return true
    if (this.transcriptionStarting) return this.transcriptionStarting
    this.liveAudioEnabled = false
    this.transcriptStatus = '같은 오디오 대상에서 Whisper 전사 준비 중'
    const transition = this.mutate('enable_audio_transcription', { token, language: this.language })
      .then(() => {
        if (this.token !== token) return false
        this.whisperEnabled = true
        this.transcriptStatus = 'Whisper 전사 연결됨'
        this.onTranscriptionEnabled?.()
        this.pollTranscription(token)
        return true
      })
      .catch(error => {
        if (this.token === token) this.transcriptStatus = 'Whisper 연결 실패 · ' + String(error)
        return false
      })
      .finally(() => {
        if (this.transcriptionStarting === transition) this.transcriptionStarting = null
        if (this.token === token) this.refresh()
      })
    this.transcriptionStarting = transition
    this.refresh()
    return transition
  }

  async stop(status = '꺼짐') {
    const token = this.token
    this.token = null
    this.includeReplyAudio = false
    const stopped = token ? this.mutate('stop_app_audio', { token }) : Promise.resolve()
    this.starting = false
    this.source = null
    this.transcriptionStarting = null
    clearTimeout(this.timer)
    clearTimeout(this.transcriptTimer)
    clearTimeout(this.liveTimer)
    clearTimeout(this.statusTimer)
    this.liveAudioSeq = 0
    this.liveStatus = null
    this.sceneCutAt = 0
    this.mode = 'off'
    this.whisperEnabled = false
    this.lastSentAudioAt = 0
    this.lastSentDurationMs = 0
    this.transcriptStatus = ''
    this.lastTranscript = ''
    this.dialogue = []
    this.worker?.terminate()
    this.worker = null
    this.recent = []
    this.status = status
    if (token) this.onStopped?.()
    this.refresh()
    await stopped.catch(error => {
      if (!this.token) {
        this.status = '소리 공유 종료 실패 · ' + String(error)
        this.refresh()
      }
    })
  }
}
