/**
 * Module 6 — Intervention Policy (Report Section 5):
 *
 * Default state is SILENCE. Never speaks merely because time elapsed.
 * - Normal video playback -> `silent` (observe and record memory only; 0 GPU proactive chatter).
 *   (Optional opt-in `videoChatterEnabled` toggle, strictly OFF by default per Q1.)
 * - Permitted Desktop work window encounters the SAME error repeatedly (`seenCount >= 2` or
 *   persisted `>= repeatWindowMs`) -> emits `propose_help` EXACTLY ONCE and locks its fingerprint.
 * - While the already-reported error remains on screen -> `silent` (0 repeated nags).
 * - Once the error clears for `clearMisses` consecutive polls -> unlocks fingerprint so a fresh
 *   recurrence later can be suggested once again.
 * - Background policy NEVER authorizes tool execution (`action` is strictly user-initiated + approved).
 */

export class InterventionPolicy {
  constructor(options = {}) {
    this.minSeenBeforeProposal = Number(options.minSeenBeforeProposal ?? 2)
    this.minPersistMsBeforeProposal = Number(options.minPersistMsBeforeProposal ?? 3_000)
    this.clearMissesRequired = Number(options.clearMissesRequired ?? 3)
    this.postUserGraceMs = Number(options.postUserGraceMs ?? 15_000)
    this.proposalCooldownMs = Number(options.proposalCooldownMs ?? 15_000)

    // Map<fingerprint, { firstSeenMs, lastSeenMs, seenCount, notified, missedPolls, lastSignal }>
    this.errorLedger = new Map()
    this.lastProposalAtMs = 0
  }

  reset() {
    this.errorLedger.clear()
    this.lastProposalAtMs = 0
  }

  /**
   * Ingests a permitted DesktopSnapshot (source === 'desktop') and updates error occurrence ledger.
   * Video playback pages (`isMediaPlaybackUrl === true`) or empty targets never register desktop errors.
   */
  observeDesktopSnapshot(snapshot, nowMs = Date.now()) {
    const activeFps = new Set()
    const validDesktopErrors =
      snapshot && snapshot.activeTarget && !snapshot.isMediaPlaybackUrl && Array.isArray(snapshot.errors)
        ? snapshot.errors
        : []

    for (const err of validDesktopErrors) {
      if (!err?.fingerprint) continue
      activeFps.add(err.fingerprint)
      const prev = this.errorLedger.get(err.fingerprint)
      if (!prev) {
        this.errorLedger.set(err.fingerprint, {
          firstSeenMs: nowMs,
          lastSeenMs: nowMs,
          seenCount: 1,
          notified: false,
          missedPolls: 0,
          lastSignal: err,
        })
      } else {
        prev.lastSeenMs = nowMs
        prev.seenCount += 1
        prev.missedPolls = 0
        prev.lastSignal = err
      }
    }

    // Track disappearance so resolved errors clear after `clearMissesRequired` polls
    for (const [fp, rec] of this.errorLedger.entries()) {
      if (!activeFps.has(fp)) {
        rec.missedPolls += 1
        if (rec.missedPolls >= this.clearMissesRequired) {
          this.errorLedger.delete(fp)
        }
      }
    }
  }

  /**
   * Evaluates whether the agent should intervene right now.
   * Returns `{ decision: 'silent' | 'propose_help' | 'video_chatter', reason, errorSignal? }`.
   * NEVER returns an autonomous tool-execution decision!
   */
  evaluate({
    nowMs = Date.now(),
    inAnswerTurn = false,
    userTyping = false,
    lastUserTurnAtMs = 0,
    videoChatterEnabled = false,
    videoChatterCandidate = null,
  } = {}) {
    if (inAnswerTurn) {
      return { decision: 'silent', reason: 'in_answer_turn' }
    }
    if (userTyping) {
      return { decision: 'silent', reason: 'user_typing' }
    }

    // 1) Check permitted Desktop recurring errors FIRST (P1 core behavior)
    for (const rec of this.errorLedger.values()) {
      if (rec.missedPolls > 0) continue
      if (rec.notified) {
        // Already proposed for this exact persistent error -> NEVER repeat!
        continue
      }
      const persistedMs = rec.lastSeenMs - rec.firstSeenMs
      const isRepeated = rec.seenCount >= this.minSeenBeforeProposal && persistedMs >= this.minPersistMsBeforeProposal
      if (!isRepeated) {
        continue
      }
      if (this.lastProposalAtMs > 0 && nowMs - this.lastProposalAtMs < this.proposalCooldownMs) {
        return { decision: 'silent', reason: 'proposal_cooldown' }
      }
      return {
        decision: 'propose_help',
        reason: 'recurring_desktop_error',
        errorSignal: rec.lastSignal,
        seenCount: rec.seenCount,
        persistedMs,
      }
    }

    // 2) If all active desktop errors are already notified, stay silent
    const hasActiveNotifiedError = Array.from(this.errorLedger.values()).some(
      r => r.missedPolls === 0 && r.notified
    )
    if (hasActiveNotifiedError) {
      return { decision: 'silent', reason: 'error_already_notified' }
    }

    // 3) Default state on normal video playback is SILENCE (Report Section 5).
    // Only allow optional video chatter if user explicitly enabled the opt-in toggle (default OFF).
    if (!videoChatterEnabled) {
      return { decision: 'silent', reason: 'observe_only_default' }
    }
    if (lastUserTurnAtMs > 0 && nowMs - lastUserTurnAtMs < this.postUserGraceMs) {
      return { decision: 'silent', reason: 'post_user_turn_grace' }
    }
    if (videoChatterCandidate?.allow) {
      return { decision: 'video_chatter', reason: videoChatterCandidate.reason }
    }
    return { decision: 'silent', reason: videoChatterCandidate?.reason || 'idle_scene' }
  }

  /**
   * Permanently marks an error fingerprint as notified while it persists (prevents repeat spam).
   */
  markErrorNotified(fingerprint, nowMs = Date.now()) {
    const rec = this.errorLedger.get(fingerprint)
    if (rec) {
      rec.notified = true
    } else if (fingerprint) {
      this.errorLedger.set(fingerprint, {
        firstSeenMs: nowMs,
        lastSeenMs: nowMs,
        seenCount: this.minSeenBeforeProposal,
        notified: true,
        missedPolls: 0,
        lastSignal: { fingerprint },
      })
    }
    this.lastProposalAtMs = nowMs
  }
}
