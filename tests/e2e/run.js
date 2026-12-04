// E2E: binary thật (--headless) + CLI giả, qua đúng HTTP/SSE mà bridge.js dùng. Hermetic: data dir,
// CLAUDE_CONFIG_DIR và project đều nằm trong tmp. Chạy: node tests/e2e/run.js target/debug/devhub
const {spawn}=require('child_process');const fs=require('fs');const os=require('os');const path=require('path');
const bin=path.resolve(process.argv[2]||'target/debug/devhub');
const tmp=fs.mkdtempSync(path.join(os.tmpdir(),'devhub-e2e-'));const data=path.join(tmp,'data');const proj=path.join(tmp,'proj');
fs.mkdirSync(path.join(data,'devhub'),{recursive:true});fs.mkdirSync(proj);fs.mkdirSync(path.join(tmp,'claude'));
const fake=path.join(__dirname,'fake-claude.js');const log=path.join(tmp,'fake.log');
fs.writeFileSync(path.join(data,'config.json'),JSON.stringify({passcode:'1234',port:0,claude:{executable:fake,model:'',effort:'',appendSystemPrompt:'',autoCompact:''}}));
fs.writeFileSync(path.join(data,'devhub','workspaces.json'),JSON.stringify({version:1,workspaces:[{id:'w1',name:'W',createdAt:1,updatedAt:1}],projects:[{id:'p1',workspaceId:'w1',name:'proj',rootPath:proj,createdAt:1,updatedAt:1}]}));
fs.writeFileSync(path.join(data,'devhub','sessions.json'),JSON.stringify({version:1,sessions:[]}));
let fails=0;const ok=(c,m)=>{console.log((c?'✅ ':'❌ ')+m);if(!c)fails++;};
const srv=spawn(bin,['--headless','--port','0'],{env:{...process.env,DEVHUB_DATA_DIR:data,CLAUDE_CONFIG_DIR:path.join(tmp,'claude'),FAKE_LOG:log}});
let base;const ready=new Promise(r=>{srv.stderr.on('data',d=>{const m=/http:\/\/127\.0\.0\.1:(\d+)/.exec(String(d));if(m&&!base){base='http://127.0.0.1:'+m[1];r();}});});
const msgs=[];let waiters=[];
function waitFor(pred,ms=8000){const hit=msgs.find(pred);if(hit)return Promise.resolve(hit);return new Promise((res,rej)=>{const t=setTimeout(()=>rej(new Error('timeout: '+pred)),ms);waiters.push({pred,res:x=>{clearTimeout(t);res(x);}});});}
function take(){msgs.length=0;}
(async()=>{try{
  await ready;
  const bad=await fetch(base+'/api/login',{method:'POST',body:JSON.stringify({code:'0000'})});ok(bad.status===401,'passcode sai → 401');
  ok((await fetch(base+'/api/sessions')).status===401,'chưa có cookie → 401');
  const good=await fetch(base+'/api/login',{method:'POST',body:JSON.stringify({code:'1234'})});ok(good.status===204,'passcode đúng → 204');
  const cookie=good.headers.get('set-cookie').split(';')[0];const H={cookie};
  ok((await fetch(base+'/',{headers:H})).headers.get('content-security-policy').includes("default-src 'none'"),'trang chính có CSP');
  ok((await fetch(base+'/api/sessions',{headers:{...H,origin:'http://evil.example'}})).status===403,'cross-origin → 403');
  // SSE
  const res=await fetch(base+'/api/stream',{headers:H});const rd=res.body.getReader();let sbuf='';
  (async()=>{try{while(true){const {value,done}=await rd.read();if(done)break;sbuf+=Buffer.from(value).toString();let i;while((i=sbuf.indexOf('\n\n'))>=0){const fr=sbuf.slice(0,i);sbuf=sbuf.slice(i+2);const d=fr.split('\n').filter(l=>l.startsWith('data:')).map(l=>l.slice(5).replace(/^ /,'')).join('\n');if(!d)continue;const x=JSON.parse(d);msgs.push(x);waiters=waiters.filter(w=>{if(w.pred(x)){w.res(x);return false;}return true;});}}}catch{}})();
  const hello=await waitFor(x=>x.type==='hello');const c=hello.clientId;ok(!!c,'SSE hello có clientId');
  let seq=0;const post=m=>fetch(base+'/api/msg?c='+c,{method:'POST',headers:H,body:JSON.stringify({...m,__id:'t'+(++seq)})});
  ok((await fetch(base+'/api/msg?c=nope',{method:'POST',headers:H,body:'{}'})).status===409,'client lạ → 409');
  await post({type:'openProject',projectId:'p1'});await waitFor(x=>x.type==='draftSelected');ok(true,'openProject → draftSelected');
  await post({type:'sendPrompt',text:'hello'});
  const sel=await waitFor(x=>x.type==='sessionSelected');const sid=sel.session.nativeSessionId;ok(sel.session.status==='running','lượt đầu: session running');
  await waitFor(x=>x.type==='event'&&x.event.type==='turn_done');
  const done=await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='done');ok(done.session.usage&&done.session.usage.inputTokens===10,'xong lượt: status done + usage cộng vào');
  ok(msgs.some(x=>x.type==='event'&&x.event.type==='assistant_delta'&&x.event.text==='hello'),'delta stream tới client');
  take();await post({type:'sendPrompt',text:'again'});await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='done');
  ok(fs.readFileSync(log,'utf8').trim().split('\n').length===1,'lượt 2 dùng lại process cũ (không spawn lại)');
  take();await post({type:'sendPrompt',text:'slow one'});await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='running');
  await post({type:'sendPrompt',text:'queued msg'});const q=await waitFor(x=>x.type==='queue'&&x.items.length===1);ok(q.items[0].text==='queued msg','đang chạy → tin vào hàng chờ');
  await waitFor(x=>x.type==='event'&&x.event.type==='assistant_delta'&&x.event.text==='queued msg',10000);ok(true,'hàng chờ tự xả sau khi lượt xong');
  await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='done'&&msgs.some(y=>y.type==='event'&&y.event.text==='queued msg'));
  take();await post({type:'sendPrompt',text:'perm please'});const perm=await waitFor(x=>x.type==='permission');ok(perm.request.toolName==='Bash','permission tới client');
  await post({type:'permissionResponse',requestId:perm.request.requestId,allow:true});
  await waitFor(x=>x.type==='event'&&x.event.type==='assistant_delta'&&/\[allow\]/.test(x.event.text));ok(true,'allow đi về CLI');
  await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='done');
  take();await post({type:'sendPrompt',text:'slow cancel me'});await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='running');
  await post({type:'cancel'});const can=await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='cancelled');ok(!!can,'Stop → cancelled');
  await new Promise(r=>setTimeout(r,1500));
  take();await post({type:'setOption',kind:'model',value:'sonnet'});await waitFor(x=>x.type==='optionsChanged'&&x.model==='sonnet');
  await post({type:'sendPrompt',text:'after model'});await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='done');
  const spawns=fs.readFileSync(log,'utf8').trim().split('\n').map(JSON.parse);const last=spawns[spawns.length-1].args;
  ok(last.includes('--resume')&&last.includes(sid)&&last[last.indexOf('--model')+1]==='sonnet','đổi model → spawn lại với --resume + --model');
  const list=await (await fetch(base+'/api/sessions',{headers:H})).json();ok(list.sessions.some(s=>s.nativeSessionId===sid&&s.projectName==='proj'),'/api/sessions có session + projectName');
  const ch=await (await fetch(base+'/api/choices?kind=slash&c='+c,{headers:H})).json();ok(ch.items.some(i=>i.label==='/review'),'slash lấy từ init của CLI');
  ok((await fetch(base+'/api/file?f='+encodeURIComponent('/etc/passwd'),{headers:H})).status===403,'/api/file chặn file không phải media');
  // Mở lại từ client thứ hai: buffer phải trả đủ lịch sử
  const r2=await fetch(base+'/api/stream',{headers:H});const rd2=r2.body.getReader();let b2='';const m2=[];
  const pump2=(async()=>{try{while(true){const {value,done}=await rd2.read();if(done)break;b2+=Buffer.from(value).toString();let i;while((i=b2.indexOf('\n\n'))>=0){const fr=b2.slice(0,i);b2=b2.slice(i+2);const d=fr.split('\n').filter(l=>l.startsWith('data:')).map(l=>l.slice(5).replace(/^ /,'')).join('\n');if(d)m2.push(JSON.parse(d));}}}catch{}})();
  await new Promise(r=>setTimeout(r,300));const c2=m2.find(x=>x.type==='hello').clientId;
  await fetch(base+'/api/msg?c='+c2,{method:'POST',headers:H,body:JSON.stringify({type:'openSession',provider:'claude',id:sid})});
  await new Promise(r=>setTimeout(r,500));const s2=m2.find(x=>x.type==='sessionSelected');
  ok(s2&&s2.events.filter(e=>e.type==='user_message').length===7,'client thứ 2 mở session thấy đủ 7 tin người dùng (có '+(s2?s2.events.filter(e=>e.type==='user_message').length:0)+')');
  rd2.cancel().catch(()=>{});
}catch(e){ok(false,'lỗi: '+(e.stack||e));}
  srv.kill('SIGINT');await new Promise(r=>srv.on('exit',r));
  const saved=JSON.parse(fs.readFileSync(path.join(data,'devhub','sessions.json'),'utf8'));
  ok(saved.sessions.length===1&&saved.sessions[0].model==='sonnet','tắt app → sessions.json đã ghi (model sonnet)');
  const live=require('child_process').execSync('ps -axo pid=,command=').toString().split('\n').filter(l=>l.includes(fake)&&!l.includes('ps -axo'));
  ok(live.length===0,'không còn process CLI giả nào sau khi tắt ('+live.length+')');
  console.log(fails?`FAIL ${fails}`:'ALL OK');fs.rmSync(tmp,{recursive:true,force:true});process.exit(fails?1:0);
})();
