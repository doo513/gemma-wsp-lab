"""Opt-in field test for a local AIRI --watch-study --field-study build.
Runs the actual unmodified MV3 package in an ephemeral Chrome for Testing
profile and observes real public YouTube playback. No application events,
player timestamps, chat messages or model results are synthesized.
"""
import argparse
import json
import os
from pathlib import Path
import re
import tempfile
import time
from probe import ROOT,sync_playwright

def log(**entry):
    print(json.dumps(dict(at=int(time.time()*1000),**entry),ensure_ascii=True),flush=True)

def study_since(t,video):
    metrics=Path(os.environ['LOCALAPPDATA'])/'com.local.airi-companion/logs/agent-metrics.jsonl'
    if not metrics.exists():return {}
    with metrics.open('rb') as f:
        f.seek(max(0,metrics.stat().st_size-256000))
        for line in reversed(f.readlines()):
            try: item=json.loads(line)
            except (ValueError,UnicodeError):continue
            if item.get('at',0)<t:break
            d=item.get('data',{})
            if item.get('kind')=='watch_study' and ('-'+video+'@') in d.get('key',''):
                return {k:d.get(k) for k in ['stage','key','elapsedMs','frames','captionLines','asrLines','pcmPackets','chatState','chatStats','bridgeVersion']}
    return {}

def run(video,seconds,captions,live,headed,start_at,probe_player):
    if not re.fullmatch('[A-Za-z0-9_-]{11}',video):raise ValueError('video ID required')
    ext=(ROOT/'extension').resolve()
    with tempfile.TemporaryDirectory(prefix='airi-public-') as temp,sync_playwright() as pw:
        chrome=Path(os.environ.get('AIRI_TEST_CHROMIUM',pw.chromium.executable_path))
        if not chrome.is_file():
            chrome=next((Path(os.environ['LOCALAPPDATA'])/'ms-playwright').glob('chromium-*/chrome-win64/chrome.exe'))
        profile=pw.chromium.launch_persistent_context(temp,executable_path=str(chrome),
            headless=not headed,viewport=dict(width=1320,height=820),
            args=[f'--disable-extensions-except={ext}',f'--load-extension={ext}'])
        try:
            profile.set_default_timeout(10000)
            worker=profile.service_workers[0] if profile.service_workers else profile.wait_for_event('serviceworker')
            if not re.fullmatch('chrome-extension://[a-p]{32}/background.js',worker.url):raise RuntimeError('unexpected worker')
            popup=profile.new_page()
            popup.goto(worker.url.rsplit('/',1)[0]+'/popup.html')
            page=profile.new_page()
            url='https://www.youtube.com/watch?v='+video+('' if live else f'&t={start_at}s')
            page.goto(url,wait_until='domcontentloaded',timeout=35000)
            page.wait_for_selector('#movie_player video',state='attached',timeout=15000)
            page.bring_to_front()
            if not page.url.startswith('https://www.youtube.com/watch?v='+video):
                raise RuntimeError('not a public watch page')
            if popup.url!=worker.url.rsplit('/',1)[0]+'/popup.html':raise RuntimeError('not the extension')
            start=int(time.time()*1000)
            # Pair only through our own popup, like bridge.py. Never put the
            # pairing value in a command, trace, page script or profile store.
            token=(Path(os.environ['APPDATA'])/'com.local.airi-companion/bridge-token.txt').read_text(encoding='utf8').strip()
            ok=popup.evaluate("""async ([video,token,audio])=>{
              const [tab]=await chrome.tabs.query({active:true,currentWindow:true})
              const url=new URL(tab.url)
              if(url.origin!=='https://www.youtube.com'||url.searchParams.get('v')!==video)return false
              const result=await chrome.runtime.sendMessage({target:'background',command:'connect_current_tab',
                token,tabId:tab.id,mode:'auto',vodPolicy:'adaptive',audioAllowed:audio,cropAllowed:false})
              const state=await chrome.runtime.sendMessage({target:'background',command:'get_popup_state'})
              return {connected:!!result?.ok,track:!!state?.wsStatus?.hasAudio}
            }""",[video,token,live])
            del token
            if not ok or not ok['connected']:raise RuntimeError('extension did not connect')
            log(video=video,launch=ok,browser=profile.browser.version)
            def bridge_status():
                return popup.evaluate("""async ()=>{
                  const s=await chrome.runtime.sendMessage({target:'background',command:'get_popup_state'})
                  const m=s?.mediaState
                  return {connected:s?.wsStatus?.connected,permitted:s?.wsStatus?.liveChat,
                    phase:s?.wsStatus?.phase,hasAudio:s?.wsStatus?.hasAudio,sent:s?.wsStatus?.sent,
                    ready:m?.playerReady,live:m?.isLive,chat:m?.chatState,stats:m?.chatStats,
                    playerError:m?.playerError,index:m?.indexState}
                }""")
            retries=0
            complete=False
            origin=time.monotonic()
            last=-30
            played=False
            last_skip=-15
            started_captions=False
            jumped=False
            while time.monotonic()-origin<seconds+140:
                elapsed=time.monotonic()-origin
                info=page.evaluate("""()=>{
                  const player=document.querySelector('#movie_player')
                  const v=player?.querySelector('video')
                  if (!v)return null
                  const badge=player.querySelector('.ytp-live-badge')
                  const ad=player.classList.contains('ad-showing')||player.classList.contains('ad-interrupting')
                  const edge=v.seekable.length?v.seekable.end(v.seekable.length-1):null
                  const cc=player.querySelector('.ytp-subtitles-button')
                  return {position:v.currentTime,paused:v.paused,ready:v.readyState,ended:v.ended,ad,
                    live:!!badge?.getClientRects().length,atEdge:badge?.getAttribute('aria-disabled')==='true'||badge?.disabled,
                    edge:edge&&Math.round(edge-v.currentTime),
                    captions:cc?.getAttribute('aria-pressed'),ccVisible:!!cc?.getClientRects().length,
                    shownCues:document.querySelectorAll('.ytp-caption-window-container .ytp-caption-segment').length,
                    failure:!!document.querySelector('.ytp-error:not([hidden]) .ytp-error-content-wrap'),
                    current:new URL(location.href).searchParams.get('v')}
                }""")
                if info and info['current']!=video:break
                if info and info['paused'] and not info['ended'] and info['ready']>=1 and not played:
                    page.locator('#movie_player').press('k')
                    played=True
                if info and info['ad'] and elapsed-last_skip>4:
                    skip=page.locator('#movie_player .ytp-skip-ad-button:visible, #movie_player .ytp-ad-skip-button:visible')
                    if skip.count() and skip.first.is_enabled():
                        skip.first.click(timeout=2500)
                        last_skip=elapsed
                if info and not info['ad']:
                    if live and info['live'] and not info['atEdge'] and not jumped and (info.get('edge') or 0)>15:
                        button=page.locator('#movie_player .ytp-live-badge')
                        if button.count() and button.first.is_enabled():
                            button.first.click(timeout=3000)
                        jumped=True
                    if captions and not started_captions and info['ccVisible'] and info.get('captions')=='false':
                        page.locator('#movie_player .ytp-subtitles-button').first.click(timeout=3000)
                        started_captions=True
                if info and info['failure'] and not info['ready'] and elapsed>10:
                    # Give the normal extension heartbeat one cycle to report
                    # what happened, independently of the page's error UI.
                    for _ in range(16):
                        snapshot=bridge_status()
                        if snapshot.get('playerError'):break
                        page.wait_for_timeout(250)
                    log(video=video,error='player_error',retries=retries,extension=snapshot)
                    if probe_player:
                        if not snapshot.get('connected') or not snapshot.get('playerError'):
                            raise RuntimeError('could not distinguish player error from transport loss')
                        return
                    if retries:break
                    retries+=1
                    page.reload(wait_until='domcontentloaded',timeout=35000)
                    played=started_captions=jumped=False
                    page.wait_for_timeout(2000)
                    continue
                if elapsed-last>=10:
                    last=elapsed
                    study=study_since(start,video)
                    status=bridge_status()
                    count=None
                    for frame in page.frames:
                        if frame.url.startswith('https://www.youtube.com/live_chat?'):
                            try:count=frame.locator('yt-live-chat-text-message-renderer').count()
                            except Exception:pass
                    log(video=video,player=info,study=study,extension=status,visibleChatRows=count)
                    if study.get('stage')=='complete' or (seconds<720 and study.get('elapsedMs',0)>=seconds*1000):
                        complete=True
                        break
                    if elapsed>60 and (not status['connected'] or (not study and not (info and info['ad']))):break
                    if elapsed>65 and live and not status['live'] and info and not info['ad']:break
                    if elapsed>65 and not live and status['live']:break
                    if elapsed>60 and info and info['ended']:break
                page.wait_for_timeout(1000)
            log(video=video,complete=complete)
            if not complete:raise SystemExit(2)
        finally:
            profile.close()

if __name__=='__main__':
    parser=argparse.ArgumentParser()
    parser.add_argument('video')
    parser.add_argument('--seconds',type=int,default=720)
    parser.add_argument('--live',action='store_true')
    parser.add_argument('--captions',action='store_true')
    parser.add_argument('--headed',action='store_true',help='Use standard Chrome for Testing with its own temporary profile')
    parser.add_argument('--start-at',type=int,default=0,help='Optional VOD sample start in seconds')
    parser.add_argument('--probe-player',action='store_true',help='Check whether a native player error is distinguishable from a socket failure')
    options=parser.parse_args()
    run(**vars(options))
