"""Run by browser_media_bridge_audience in an isolated headless test profile.
The fixture is entirely local. No cookies, account, API keys or live requests.
"""
import json
import os
import shutil
import tempfile
from pathlib import Path
from probe import ROOT, sync_playwright

PLAYER = """<!doctype html><title>Fixture</title>
<div id="movie_player" class="html5-video-player"><video class="html5-main-video" muted autoplay width=640 height=360></video></div>
<iframe id=chatframe src="/live_chat?continuation=test"></iframe>
<script>
const canvas=document.createElement('canvas'), ctx=canvas.getContext('2d')
let i=0
setInterval(()=>{ctx.fillStyle='hsl('+((i+=4)%360)+'deg 60% 40%)';ctx.fillRect(0,0,300,150)},70)
document.querySelector('video').srcObject=canvas.captureStream(12)
</script>"""
CHAT = """<!doctype html><body><yt-live-chat-item-list-renderer><div id=items>
<yt-live-chat-text-message-renderer id=already><span id=message>scrollback</span></yt-live-chat-text-message-renderer>
</div></yt-live-chat-item-list-renderer></body>"""


def main():
    with tempfile.TemporaryDirectory(prefix='airi-chat-') as tmp, sync_playwright() as pw:
        ext=Path(tmp)/'extension'
        shutil.copytree(ROOT/'extension',ext)
        js=ext/'offscreen.js'
        js.write_text(js.read_text(encoding='utf8').replace('127.0.0.1:9935',os.environ['AIRI_TEST_SOCKET']),encoding='utf8')
        chrome=os.environ.get('AIRI_TEST_CHROMIUM',pw.chromium.executable_path)
        if not Path(chrome).is_file():
            chrome=str(next((Path(os.environ['LOCALAPPDATA'])/'ms-playwright').glob('chromium-*/chrome-win64/chrome.exe')))
        context=pw.chromium.launch_persistent_context(str(Path(tmp)/'profile'),executable_path=chrome,
            headless=True,args=[f'--disable-extensions-except={ext}',f'--load-extension={ext}'])
        try:
            context.set_default_timeout(12000)
            worker=context.service_workers[0] if context.service_workers else context.wait_for_event('serviceworker')
            popup=context.new_page()
            errors=[]
            popup.on('pageerror',lambda exc:errors.append(type(exc).__name__))
            popup.goto(worker.url.rsplit('/',1)[0]+'/popup.html')
            page=context.new_page()
            page.route('**/*',lambda r:r.fulfill(status=200,content_type='text/html',body=CHAT if '/live_chat?' in r.request.url else PLAYER))
            page.goto("https://www.youtube.com/watch?v=airiFixture")
            page.wait_for_function("document.querySelector('video').readyState>=2")
            page.bring_to_front()
            result=popup.evaluate("""async token=>{
                const [tab]=await chrome.tabs.query({active:true,currentWindow:true})
                if (!tab.url.endsWith('watch?v=airiFixture'))throw Error('wrong fixture')
                return chrome.runtime.sendMessage({target:'background',command:'connect_current_tab',
                    token, tabId:tab.id,mode:'live',vodPolicy:'adaptive',audioAllowed:false,cropAllowed:false})
            }""",os.environ['AIRI_TEST_BRIDGE'])
            assert result.get('ok'),result
            def status():
                print('AIRI_CHAT',popup.evaluate("""async ()=>{
                    const s=await chrome.runtime.sendMessage({target:'background',command:'get_popup_state'})
                    return [s.wsStatus?.liveChat,s.mediaState?.chatReady,s.mediaState?.chatState,s.mediaState?.chatStats]
                }"""),flush=True)
            page.wait_for_timeout(3500)
            status()
            chat=page.frame_locator('#chatframe').locator('#items')
            chat.evaluate("""list=>{
                const item=list.firstElementChild.cloneNode(true)
                item.id='one'
                item.querySelector('#message').textContent='nice play'
                list.appendChild(item)
                const late=item.cloneNode(true)
                late.id='two'
                late.querySelector('#message').textContent=' '
                list.appendChild(late)
                setTimeout(()=>late.querySelector('#message').firstChild.data='good catch',150)
                setTimeout(()=>list.appendChild(item.cloneNode(true)),300)
            }""")
            page.wait_for_timeout(3700)
            status()
            # Verify the popup after restoration, without a second connect.
            popup.bring_to_front()
            popup.locator('#info-box').filter(has_text='전송 2건').wait_for(state='visible',timeout=5000)
            assert popup.locator('#status-badge').inner_text().startswith('라이브')
            assert not errors,errors
            print('AIRI_POPUP live counts refreshed',flush=True)
            if input()!='done': raise RuntimeError('probe failed')
        finally:
            context.close()

if __name__=='__main__':
    main()
