/**
 * Module 5 — Intent Tracker:
 * Strictly separates:
 * 1. `explicitRequest` (`trust = 'trusted_user'`) — ONLY from direct user chat input; sole channel
 *    permitted to trigger inspection or propose an approval-gated desktop action.
 * 2. `inferredWorkGoal` (`trust = 'observed_ui'`) — Derived from permitted `DesktopObserver` snapshots.
 * 3. `watchingContext` (`trust = 'untrusted_media'`) — Passive video playback state.
 *
 * Security invariant: Text from `untrusted_media` or `observed_ui` can NEVER be promoted into an
 * `explicitRequest` or self-authorize any tool call.
 */

import { clipText } from './context-memory.mjs'

const ACTION_INTENT_PATTERNS = [
  { kind: 'reload_page', re: /(새로고침|리로드|다시\s*불러와|reload|refresh)/iu },
  { kind: 'invoke_retry_control', re: /(다시\s*시도\s*눌러|재시도\s*버튼|오류\s*해결|해결해|고쳐\s*줘|버튼\s*눌러|클릭해)/iu },
  { kind: 'focus_work_window', re: /(작업\s*창\s*띄워|브라우저\s*열어|창\s*포커스|앞으로\s*가져와)/iu },
  { kind: 'inspect_work_window', re: /(작업\s*화면\s*확인|브라우저\s*확인|오류\s*확인|에러\s*확인|무슨\s*오류|왜\s*안\s*돼|점검해|확인해\s*줘)/iu },
]

export class IntentTracker {
  constructor() {
    this.explicitRequest = null // { id, text, actionIntent, atMs, trust: 'trusted_user' }
    this.inferredWorkGoal = null // { hwnd, title, url, activeErrors[], interactiveControls[], updatedAtMs, trust: 'observed_ui' }
    this.watchingContext = null // { title, videoId, positionMs, playbackStatus, updatedAtMs, trust: 'untrusted_media' }
  }

  /**
   * Records an explicit user utterance (the ONLY trusted source of execution intent).
   */
  recordExplicitUserRequest(text, { requestId = '', nowMs = Date.now() } = {}) {
    const clean = clipText(text, 240)
    if (!clean) return null
    let actionIntent = null
    for (const pat of ACTION_INTENT_PATTERNS) {
      if (pat.re.test(clean)) {
        actionIntent = pat.kind
        break
      }
    }
    this.explicitRequest = {
      id: requestId || `req-${nowMs}`,
      text: clean,
      actionIntent,
      atMs: nowMs,
      trust: 'trusted_user',
    }
    return this.explicitRequest
  }

  /**
   * Updates inferred desktop work goal from a permitted DesktopSnapshot.
   * Structurally NEVER mutates `explicitRequest`.
   */
  updateDesktopObservation(snapshot, nowMs = Date.now()) {
    if (!snapshot || !snapshot.activeTarget) {
      this.inferredWorkGoal = null
      return null
    }
    this.inferredWorkGoal = {
      hwnd: snapshot.activeTarget.hwnd,
      pid: snapshot.activeTarget.pid,
      exe: snapshot.activeTarget.exe,
      title: clipText(snapshot.documentTitle || snapshot.activeTarget.title || '', 120),
      url: String(snapshot.url || '').slice(0, 240),
      isMediaPlaybackUrl: Boolean(snapshot.isMediaPlaybackUrl),
      activeErrors: Array.isArray(snapshot.errors) ? snapshot.errors.slice(0, 4) : [],
      interactiveControls: Array.isArray(snapshot.interactiveControls)
        ? snapshot.interactiveControls.slice(0, 24)
        : [],
      updatedAtMs: snapshot.observedAtMs || nowMs,
      trust: 'observed_ui',
    }
    return this.inferredWorkGoal
  }

  /**
   * Updates passive video watching context.
   * Structurally NEVER mutates `explicitRequest` or `inferredWorkGoal.activeErrors`.
   */
  updateVideoObservation(episode, nowMs = Date.now()) {
    if (!episode) {
      this.watchingContext = null
      return null
    }
    this.watchingContext = {
      title: clipText(episode.title || '', 120),
      videoId: episode.videoId || '',
      positionMs: Number(episode.positionMs || 0),
      playbackStatus: episode.playbackStatus || 'unknown',
      updatedAtMs: nowMs,
      trust: 'untrusted_media',
    }
    return this.watchingContext
  }

  /**
   * Selects a safe candidate control from the permitted Desktop snapshot when the user
   * explicitly asked to retry/fix/click something. Returns null if no explicit trusted request exists.
   */
  suggestApprovedActionCandidate() {
    if (!this.explicitRequest || this.explicitRequest.trust !== 'trusted_user') {
      return null
    }
    const work = this.inferredWorkGoal
    if (!work || !work.hwnd || work.isMediaPlaybackUrl) {
      return null
    }
    const intent = this.explicitRequest.actionIntent
    if (!intent || intent === 'inspect_work_window') {
      return null
    }
    if (intent === 'reload_page') {
      return {
        kind: 'browser_reload',
        targetHwnd: work.hwnd,
        targetTitle: work.title,
        label: `'${work.title}' 페이지 새로고침`,
        args: {},
      }
    }
    if (intent === 'focus_work_window') {
      return {
        kind: 'focus_window',
        targetHwnd: work.hwnd,
        targetTitle: work.title,
        label: `'${work.title}' 창 앞으로 가져오기`,
        args: {},
      }
    }
    if (intent === 'invoke_retry_control') {
      // Match a verified UIA button from DesktopObserver (retry / refresh / fix / reset / close error)
      const retryRe = /(다시\s*시도|재시도|retry|새로고침|refresh|해결|복구|확인|닫기|reset|clear)/iu
      const match = work.interactiveControls.find(c => retryRe.test(c.name || ''))
      if (match) {
        return {
          kind: 'uia_invoke_control',
          targetHwnd: work.hwnd,
          targetTitle: work.title,
          label: `'${work.title}'의 [${match.name}] 버튼 실행`,
          args: {
            controlId: match.controlId,
            controlName: match.name,
            controlType: match.controlType,
          },
        }
      }
      // Fallback: offer page reload (still requires explicit user approval click!)
      return {
        kind: 'browser_reload',
        targetHwnd: work.hwnd,
        targetTitle: work.title,
        label: `'${work.title}' 페이지 새로고침으로 재시도`,
        args: {},
      }
    }
    return null
  }

  formatDesktopContextPrompt() {
    const work = this.inferredWorkGoal
    if (!work) return ''
    const lines = [`[허용된 작업 창 (Desktop)]`, `- 창: ${work.title}${work.url ? ` (${work.url})` : ''}`]
    if (work.activeErrors.length) {
      for (const err of work.activeErrors) {
        lines.push(`- 감지된 실제 오류 [${err.category}]: ${err.summary}`)
      }
    } else {
      lines.push('- 감지된 오류: 없음')
    }
    if (work.interactiveControls.length) {
      const names = work.interactiveControls.slice(0, 8).map(c => c.name).join(', ')
      lines.push(`- 조작 가능 버튼(UIA): ${names}`)
    }
    return lines.join('\n')
  }

  clearAll() {
    this.explicitRequest = null
    this.inferredWorkGoal = null
    this.watchingContext = null
  }
}
