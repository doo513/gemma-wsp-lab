"""Local-only MV3 fixture, invoked by Rust's browser_media_bridge test."""
import json
import os
from pathlib import Path
import shutil
import tempfile
from probe import ROOT, fixtures, sync_playwright


def main(clip=None, extension=ROOT/'extension', on_connected=None, policy=None):
    # The only extension changes in this temporary copy are the loopback
    # fixture origin (no user gesture to grant activeTab) and a random WS port.
    with tempfile.TemporaryDirectory(prefix="airi-test-") as td, fixtures(clip) as (url,_), sync_playwright() as pw:
        tmp=Path(td)
        ext=tmp/'extension'
        shutil.copytree(extension,ext)
        manifest=ext/'manifest.json'
        cfg=json.loads(manifest.read_text(encoding='utf-8'))
        cfg['host_permissions']=['http://127.0.0.1/*']
        manifest.write_text(json.dumps(cfg),encoding='utf-8')
        js=ext/'offscreen.js'
        js.write_text(js.read_text(encoding='utf8').replace('127.0.0.1:9935',os.environ['AIRI_TEST_SOCKET']),encoding='utf8')
        chromium=os.environ.get('AIRI_TEST_CHROMIUM',pw.chromium.executable_path)
        if not Path(chromium).is_file():
            chromium=str(next((Path(os.environ['LOCALAPPDATA'])/'ms-playwright').glob('chromium-*/chrome-win64/chrome.exe')))
        context=pw.chromium.launch_persistent_context(str(tmp/'profile'),executable_path=chromium,
            headless=True,args=[f'--disable-extensions-except={ext}',f'--load-extension={ext}'])
        try:
            context.set_default_timeout(12500)
            worker=context.service_workers[0] if context.service_workers else context.wait_for_event('serviceworker')
            ext_root=worker.url.rsplit('/',1)[0]
            popup=context.new_page()
            popup.goto(ext_root+'/popup.html')
            page=context.new_page()
            page.goto(url+'?fixture=ignore')
            if clip is not None:
                page.evaluate("""async () => {
                  const v=window.primary=document.querySelector('video')
                  v.muted=true
                  v.src='/clip.mp4'
                  v.addEventListener('timeupdate',()=>{if(v.currentTime>=41 && !v.paused) v.pause()})
                  await new Promise(resolve=>v.addEventListener('loadeddata',resolve,{once:true}))
                }""")
            else:
                page.evaluate("""async () => {
              const v=window.primary=document.querySelector('video')
              v.src='/clip.mp4'
              v.loop=true
              v.muted=true
              const t=v.addTextTrack('captions','cc','en')
              t.mode='hidden'
              t.addCue(new VTTCue(0,9,'AIRI local caption'))
              await v.play()
              const preview=document.createElement('video')
              preview.style.display='none'
              document.body.prepend(preview)
            }""")
            page.bring_to_front()
            result=popup.evaluate("""async ([token,policy])=>{
              const [tab]=await chrome.tabs.query({active:true,currentWindow:true})
              if (!tab.url.startsWith('http://127.0.0.1:')) throw Error('local fixture missing')
              return chrome.runtime.sendMessage({target:'background',command:'connect_current_tab',
                token,tabId:tab.id,mode:'auto',vodPolicy:policy,audioAllowed:false,cropAllowed:false})
            }""",[os.environ['AIRI_TEST_BRIDGE'],policy])
            assert result.get('ok'),result.get('error')
            print('AIRI fixture connected',context.browser.version,flush=True)
            if clip is not None:
                page.evaluate("window.primary.play()")
                page.wait_for_function("window.primary.paused && window.primary.currentTime>=41", timeout=95000)
                on_connected()
                return
            # Keep the page alive until the local Rust fixture acks a validated
            # VOD frame on stdout's companion pipe (stdin).
            if input()!='live': raise RuntimeError('host stopped')
            page.evaluate("""async () => {
              const v=window.primary
              const canvas=document.createElement('canvas')
              canvas.width=640; canvas.height=360
              const ctx=canvas.getContext('2d')
              let i=0
              window.pump=setInterval(()=>{
                ctx.fillStyle='hsl('+((i+=4)%360)+'deg 60% 40%)'
                ctx.fillRect(0,0,640,360)
              },60)
              v.srcObject=canvas.captureStream(15)
              await v.play()
            }""")
            print('AIRI stream playing',page.evaluate("window.primary.duration"),flush=True)
            if input()!='done': raise RuntimeError('host stopped')
            print('AIRI fixture complete',flush=True)
        finally:
            context.close()


if __name__=='__main__':
    main()
