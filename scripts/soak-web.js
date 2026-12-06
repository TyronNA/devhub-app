// Soak phía trang: Chrome headless (CDP, không playwright) mở trang thật của binary --headless trên
// BẢN SAO sessions/workspaces thật, đổi session lặp lại, đo heap JS + DOM sau GC. Phẳng = không leak.
// Chạy: node scripts/soak-web.js target/release/devhub [vòng]
const {spawn}=require('child_process');const fs=require('fs');const os=require('os');const path=require('path');
const bin=path.resolve(process.argv[2]||'target/release/devhub');const N=Number(process.argv[3]||300);
const CHROME=process.env.CHROME_PATH||'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const sleep=ms=>new Promise(r=>setTimeout(r,ms));
const real=path.join(os.homedir(),'Library/Application Support/devhub');
const tmp=fs.mkdtempSync(path.join(os.tmpdir(),'devhub-websoak-'));const data=path.join(tmp,'data');fs.mkdirSync(path.join(data,'devhub'),{recursive:true});
for(const f of ['sessions.json','sessions-archive.json','workspaces.json'])if(fs.existsSync(path.join(real,'devhub',f)))fs.copyFileSync(path.join(real,'devhub',f),path.join(data,'devhub',f));
const cfg=JSON.parse(fs.readFileSync(path.join(real,'config.json'),'utf8'));Object.assign(cfg,{passcode:'1234',port:0,lan:false,cliUpdateCheck:false,notify:'off',agents:[],vpn:[]});
fs.writeFileSync(path.join(data,'config.json'),JSON.stringify(cfg));
const srv=spawn(bin,['--headless','--port','0'],{env:{...process.env,DEVHUB_DATA_DIR:data}});let chrome;
const done=code=>{try{chrome&&chrome.kill('SIGKILL');}catch{}srv.kill('SIGINT');setTimeout(()=>{fs.rmSync(tmp,{recursive:true,force:true});process.exit(code);},500);};
let base;const ready=new Promise(r=>srv.stderr.on('data',d=>{const m=/http:\/\/127\.0\.0\.1:(\d+)/.exec(String(d));if(m&&!base){base='http://127.0.0.1:'+m[1];r();}}));
(async()=>{try{
  await ready;await sleep(3000);
  const login=await fetch(base+'/api/login',{method:'POST',body:JSON.stringify({code:'1234'})});const tok=login.headers.get('set-cookie').split(';')[0].split('=');
  const list=(await (await fetch(base+'/api/sessions?limit=80',{headers:{cookie:tok.join('=')}})).json()).sessions.slice(0,60);
  chrome=spawn(CHROME,['--headless=new','--remote-debugging-port=0','--user-data-dir='+path.join(tmp,'chrome'),'--no-first-run','--window-size=1080,820','about:blank']);
  const ws=await new Promise(r=>chrome.stderr.on('data',d=>{const m=/ws:\/\/[^\s]+/.exec(String(d));if(m)r(m[0]);}));
  const port=new URL(ws).port;const pages=await (await fetch(`http://127.0.0.1:${port}/json`)).json();const pg=pages.find(p=>p.type==='page');
  const sock=new WebSocket(pg.webSocketDebuggerUrl);await new Promise(r=>sock.onopen=r);let seq=0;const pend=new Map();
  sock.onmessage=ev=>{const m=JSON.parse(ev.data);if(m.id&&pend.has(m.id)){pend.get(m.id)(m);pend.delete(m.id);}};
  const cdp=(method,params={})=>new Promise(r=>{const id=++seq;pend.set(id,r);sock.send(JSON.stringify({id,method,params}));});
  const ev=async expr=>(await cdp('Runtime.evaluate',{expression:expr,awaitPromise:true,returnByValue:true})).result?.result?.value;
  await cdp('Network.enable');await cdp('Network.setCookie',{name:tok[0],value:tok[1],url:base});
  await cdp('Page.navigate',{url:base+'/'});await sleep(2500);
  const measure=async()=>{await cdp('HeapProfiler.collectGarbage');const h=(await cdp('Runtime.getHeapUsage')).result;const d=(await cdp('Memory.getDOMCounters')).result;
    return `heap ${(h.usedSize/1048576).toFixed(1)} MB · DOM ${d.nodes} node · listener ${d.jsEventListeners} · bubble ${await ev("document.querySelectorAll('#messages > *').length")}`;};
  console.log(`sessions ${list.length} · lúc mở: ${await measure()}`);
  const t0=Date.now();let slow=0;
  for(let i=0;i<N;i++){
    const s=list[i%list.length];const t=Date.now();
    // Chờ đến khi header đổi sang session mới (chat.js render xong) — đo đúng thời gian người dùng thấy.
    // Listener gắn SAU chat.js ⇒ chạy sau khi chat.js render xong sessionSelected; thêm 1 frame cho layout.
    await ev(`new Promise(r=>{const id=${JSON.stringify(s.nativeSessionId)};const t0=Date.now();
      const on=e=>{const x=e.data;if(x&&x.type==='sessionSelected'&&x.session&&x.session.nativeSessionId===id){window.removeEventListener('message',on);requestAnimationFrame(()=>r());}};
      window.addEventListener('message',on);setTimeout(()=>{window.removeEventListener('message',on);r();},5000);
      acquireVsCodeApi().postMessage({type:'openSession',provider:${JSON.stringify(s.provider)},id});})`);
    if(Date.now()-t>2500)slow++;
    if(i%50===49)console.log(`#${i+1} (${((Date.now()-t0)/1000).toFixed(0)} s): ${await measure()}`);
  }
  console.log(`xong · chờ>2.5s: ${slow}`);
  // Ảnh: mở từng session, cuộn qua mọi <img> để lazy-load chạy, rồi đếm ảnh hỏng (complete mà naturalWidth=0).
  let imgs=0,gone=0,broken=[];
  for(const s of list){
    await ev(`new Promise(r=>{const id=${JSON.stringify(s.nativeSessionId)};const on=e=>{const x=e.data;if(x&&x.type==='sessionSelected'&&x.session&&x.session.nativeSessionId===id){window.removeEventListener('message',on);requestAnimationFrame(()=>r());}};
      window.addEventListener('message',on);setTimeout(r,5000);acquireVsCodeApi().postMessage({type:'openSession',provider:${JSON.stringify(s.provider)},id});})`);
    const r=await ev(`(async()=>{const im=[...document.querySelectorAll('#messages img')];for(const i of im){i.scrollIntoView();await new Promise(r=>setTimeout(r,60));}
      // Lướt 60 ms rồi đi thì ảnh lazy nằm khuất có thể chưa bao giờ được tải — đứng lại ở từng ảnh chưa xong mới đếm là hỏng.
      for(const i of im.filter(i=>!i.complete)){i.scrollIntoView();const t0=Date.now();while(!i.complete&&Date.now()-t0<3000)await new Promise(r=>setTimeout(r,100));}
      return {gone:document.querySelectorAll('#messages .media-gone').length,n:im.length,bad:await Promise.all(im.filter(i=>i.isConnected&&(!i.complete||!i.naturalWidth)).map(async i=>{const u=i.getAttribute('src');let st='?';try{st=(await fetch(u)).status}catch(e){st='fetch-fail'}const q=new URL(u,location.href).searchParams;let f=q.get('f');if(!f&&q.get('p')){try{f=decodeURIComponent(escape(atob(q.get('p').replace(/-/g,'+').replace(/_/g,'/'))))}catch(e){f='?'}}return st+' '+f;}))};})()`);
    imgs+=r.n;gone+=r.gone;broken.push(...r.bad.map(b=>s.nativeSessionId.slice(0,8)+' '+b));
  }
  console.log(`ảnh: ${imgs} cái hiển thị trong ${list.length} session, hỏng ${broken.length}, ghi chú 'không còn trên đĩa' ${gone}`);[...new Set(broken)].slice(0,30).forEach(b=>console.log('  '+b));
  done(0);
}catch(e){console.log('lỗi',e);done(1);}})();
