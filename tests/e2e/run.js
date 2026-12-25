// E2E: binary thật (--headless) + CLI giả, qua đúng HTTP/SSE mà bridge.js dùng. Hermetic: data dir,
// CLAUDE_CONFIG_DIR và project đều nằm trong tmp. Chạy: node tests/e2e/run.js target/debug/devhub
const {spawn}=require('child_process');const fs=require('fs');const os=require('os');const path=require('path');
const bin=path.resolve(process.argv[2]||'target/debug/devhub');
const tmp=fs.mkdtempSync(path.join(os.tmpdir(),'devhub-e2e-'));const data=path.join(tmp,'data');const proj=path.join(tmp,'proj');
fs.mkdirSync(path.join(data,'devhub'),{recursive:true});fs.mkdirSync(proj);fs.mkdirSync(path.join(tmp,'claude'));
const fake=path.join(__dirname,'fake-claude.js');const log=path.join(tmp,'fake.log');
const fakeCodex=path.join(__dirname,'fake-codex.js');const clog=path.join(tmp,'fake-codex.log');const chome=path.join(tmp,'codex');fs.mkdirSync(chome);
const bot=path.join(tmp,'bot');fs.mkdirSync(bot);
require('child_process').execFileSync('sqlite3',[path.join(bot,'bot.db'),"create table threads(thread_ts text,summary text,channel text,last_active_at real);insert into threads values('1.1','old one','C1',1700000000),('2.2','','C2',1700000500);create table messages(thread_ts text,role text,text text);insert into messages values('2.2','user','{\"command\": \"review PR 9\", \"x\": 1}');"]);
fs.writeFileSync(path.join(bot,'bak-0.db'),'');
const agents=[{name:'bot',cwd:bot,status:'cat state 2>/dev/null || echo not running',start:'echo "running (pid=1)" > state',stop:'rm -f state',logs:'echo line1; echo line2; exec sleep 30'}];
fs.writeFileSync(path.join(data,'config.json'),JSON.stringify({passcode:'1234',port:0,defaultProject:'proj',agents,agentNames:{C2:'#general'},cliUpdateCheck:false,notify:'always',quota:[{name:'Table',command:['printf','G1\\tWeekly Limit\\t80%%\\t2099-01-01T00:00:00Z\\nG1\\tFive Hour Limit\\t100%%\\t\\n']},{name:'Units',command:['echo','192 units']},{name:'Bad',command:['sh','-c','echo not logged in >&2; exit 4']}],
  vpn:[{name:'office',status:`cat ${tmp}/vpnstate 2>/dev/null || echo down`,up:`printf '%s' {otp} > ${tmp}/otp; echo 'x,CONNECTED,SUCCESS,10.8.0.6' > ${tmp}/vpnstate`,down:`rm -f ${tmp}/vpnstate`,check:'echo dns broken; exit 3'}],claude:{labelModel:'lab-model',executable:fake,model:'',effort:'',appendSystemPrompt:'',autoCompact:''},
  codex:{executable:fakeCodex,home:chome,sandbox:'workspace-write',writableRoots:['~/x','rel'],model:'',effort:''},codexBiz:{executable:fakeCodex,home:path.join(tmp,'codex-biz')}}));
fs.writeFileSync(path.join(data,'devhub','workspaces.json'),JSON.stringify({version:1,workspaces:[{id:'w1',name:'W',createdAt:1,updatedAt:1}],projects:[{id:'p1',workspaceId:'w1',name:'proj',rootPath:proj,createdAt:1,updatedAt:1}]}));
fs.writeFileSync(path.join(data,'devhub','sessions.json'),JSON.stringify({version:1,sessions:[]}));
let fails=0;const ok=(c,m)=>{console.log((c?'✅ ':'❌ ')+m);if(!c)fails++;};
const srv=spawn(bin,['--headless','--port','0'],{env:{...process.env,DEVHUB_DATA_DIR:data,CLAUDE_CONFIG_DIR:path.join(tmp,'claude'),FAKE_LOG:log,FAKE_CODEX_LOG:clog}});
// `eprintln!` ghi từng mảnh: máy bận thì một dòng tới thành nhiều chunk ⇒ gom lại, và đợi hết số cổng (khoảng trắng sau nó).
const portOf=p=>new Promise(r=>{let b='';p.stderr.on('data',d=>{b+=d;const m=/http:\/\/127\.0\.0\.1:(\d+)\s/.exec(b);if(m)r('http://127.0.0.1:'+m[1]);});});
let base;const ready=portOf(srv).then(b=>{base=b;});
const msgs=[];let waiters=[];let firstSid='';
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
  const hello=await waitFor(x=>x.type==='hello');const c=hello.clientId;ok(!!c,'SSE hello có clientId');ok((await waitFor(x=>x.type==='quick')).items.length>0,'câu hay dùng tới client');
  let seq=0;const post=m=>fetch(base+'/api/msg?c='+c,{method:'POST',headers:H,body:JSON.stringify({...m,__id:'t'+(++seq)})});
  await post({type:'ready'});const dp=await waitFor(x=>x.type==='draftSelected');ok(dp.draft.project.id==='p1'&&dp.draft.provider==='claude','ready không có session → draft của defaultProject');take();
  ok((await fetch(base+'/api/msg?c=nope',{method:'POST',headers:H,body:'{}'})).status===409,'client lạ → 409');
  await post({type:'openProject',projectId:'p1'});await waitFor(x=>x.type==='draftSelected');ok(true,'openProject → draftSelected');
  take();await post({type:'runCommand',cmd:'pwd -P; echo err-line >&2\nexit 3'});const rc=await waitFor(x=>x.type==='commandDone');
  ok(rc.cwd===proj&&rc.output.includes(fs.realpathSync(proj))&&rc.output.includes('err-line')&&rc.ok===false&&!rc.timedOut,'runCommand: chạy ở root project, gộp stderr, exit≠0 → ok false');
  take();await post({type:'runCommand',cmd:'read x; echo got:$x'});const rc2=await waitFor(x=>x.type==="commandDone");ok(rc2.output.trim()==='got:','runCommand: không có stdin → read nhận EOF, không treo');
  await post({type:'sendPrompt',text:'hello'});
  const sel=await waitFor(x=>x.type==='sessionSelected');const sid=sel.session.nativeSessionId;firstSid=sid;ok(sel.session.status==='running','lượt đầu: session running');
  await waitFor(x=>x.type==='event'&&x.event.type==='turn_done');
  const done=await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='done');ok(done.session.usage&&done.session.usage.inputTokens===10,'xong lượt: status done + usage cộng vào');
  ok(msgs.some(x=>x.type==='event'&&x.event.type==='assistant_delta'&&x.event.text==='hello'),'delta stream tới client');
  {const t=await waitFor(x=>x.type==='toast'&&x.id===sid);ok(/finished/.test(t.title)&&t.provider==='claude','xong lượt: toast tới tab (notify always)')}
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
  // Người xem duy nhất rớt SSE (iPhone khoá màn hình) giữa lúc chờ quyền: thẻ phải còn, mở lại là thấy và bấm được.
  await post({type:'openProject',projectId:'p1'});await waitFor(x=>x.type==='draftSelected');
  {const rb=await fetch(base+'/api/stream',{headers:H});const rdb=rb.body.getReader();let bb='';const mb=[];
   (async()=>{try{while(true){const {value,done}=await rdb.read();if(done)break;bb+=Buffer.from(value).toString();let i;while((i=bb.indexOf('\n\n'))>=0){const fr=bb.slice(0,i);bb=bb.slice(i+2);const d=fr.split('\n').filter(l=>l.startsWith('data:')).map(l=>l.slice(5).replace(/^ /,'')).join('\n');if(d)mb.push(JSON.parse(d));}}}catch{}})();
   await new Promise(r=>setTimeout(r,300));const cb=mb.find(x=>x.type==='hello').clientId;const pb=m=>fetch(base+'/api/msg?c='+cb,{method:'POST',headers:H,body:JSON.stringify(m)});
   await pb({type:'openSession',provider:'claude',id:sid});await pb({type:'sendPrompt',text:'perm while locked'});
   for(let t=0;t<40&&!mb.some(x=>x.type==='permission');t++)await new Promise(r=>setTimeout(r,100));
   ok(mb.some(x=>x.type==='permission'),'client B nhận thẻ quyền');
   rdb.cancel().catch(()=>{});await new Promise(r=>setTimeout(r,200));
   await pb({type:'ready'});await new Promise(r=>setTimeout(r,800)); // ghi vào ống đã đóng ⇒ server mới biết B rớt
  }
  take();await post({type:'openSession',provider:'claude',id:sid});
  const again=await waitFor(x=>x.type==='permission',3000).catch(()=>null);ok(!!again,'rớt SSE không deny: mở lại chat thẻ quyền vẫn còn');
  if(again){await post({type:'permissionResponse',requestId:again.request.requestId,allow:true});
    await waitFor(x=>x.type==='event'&&x.event.type==='assistant_delta'&&/locked \[allow\]/.test(x.event.text));ok(true,'thẻ mở lại vẫn allow được');}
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
  const vid=path.join(tmp,'clip.mp4');const vbytes=require('crypto').randomBytes(5*1024*1024+123);fs.writeFileSync(vid,vbytes);const vu=base+'/api/file?f='+encodeURIComponent(vid);
  const full=Buffer.from(await (await fetch(vu,{headers:H})).arrayBuffer());ok(full.equals(vbytes),'/api/file stream đủ 5 MB, đúng từng byte');
  let rr=await fetch(vu,{headers:{...H,range:'bytes=0-1'}});ok(rr.status===206&&(await rr.arrayBuffer()).byteLength===2,'Range 0-1 → 206, 2 byte');
  rr=await fetch(vu,{headers:{...H,range:'bytes=100-'}});const rb=Buffer.from(await rr.arrayBuffer());
  ok(rr.headers.get('content-range')===`bytes 100-${100+4*1024*1024-1}/${vbytes.length}`&&rb.equals(vbytes.subarray(100,100+4*1024*1024)),'Range mở → trả tối đa 4 MB, đúng dữ liệu');
  rr=await fetch(vu,{headers:{...H,range:'bytes=-10'}});ok(Buffer.from(await rr.arrayBuffer()).equals(vbytes.subarray(-10)),'Range hậu tố -10');
  // ---------- xem file chữ (điện thoại) ----------
  {const b64=x=>Buffer.from(x).toString('base64url');const tx=x=>fetch(base+'/api/text?p='+b64(x),{headers:H});
   fs.writeFileSync(path.join(proj,'a.rs'),'fn main() {}\nline2\n');fs.writeFileSync(path.join(proj,'.env'),'SECRET=1');fs.writeFileSync(path.join(proj,'bin.dat'),Buffer.from([1,0,2]));
   fs.writeFileSync(path.join(tmp,'outside.txt'),'nope');fs.symlinkSync(path.join(tmp,'outside.txt'),path.join(proj,'link.txt'));
   const ta=await tx(path.join(proj,'a.rs'));const tj=ta.status===200?await ta.json():{};
   ok(tj.text==='fn main() {}\nline2\n'&&tj.truncated===false,'/api/text: file trong project → nội dung');
   ok((await tx(path.join(tmp,'outside.txt'))).status===403,'/api/text: ngoài project → 403');
   ok((await tx(path.join(proj,'link.txt'))).status===403,'/api/text: symlink trỏ ra ngoài → 403');
   ok((await tx(path.join(proj,'.env'))).status===403,'/api/text: .env → 403');
   ok((await tx(path.join(proj,'bin.dat'))).status===415,'/api/text: file nhị phân → 415');
   ok((await tx(proj+'/../'+path.basename(tmp)+'/outside.txt')).status===403,'/api/text: có .. → 403');
   ok((await fetch(base+'/api/text?p='+b64(path.join(proj,'a.rs')))).status===401,'/api/text: không cookie → 401');
   for(const f of ['a.rs','.env','bin.dat','link.txt'])fs.rmSync(path.join(proj,f));}
  // Mở lại từ client thứ hai: buffer phải trả đủ lịch sử
  const r2=await fetch(base+'/api/stream',{headers:H});const rd2=r2.body.getReader();let b2='';const m2=[];
  const pump2=(async()=>{try{while(true){const {value,done}=await rd2.read();if(done)break;b2+=Buffer.from(value).toString();let i;while((i=b2.indexOf('\n\n'))>=0){const fr=b2.slice(0,i);b2=b2.slice(i+2);const d=fr.split('\n').filter(l=>l.startsWith('data:')).map(l=>l.slice(5).replace(/^ /,'')).join('\n');if(d)m2.push(JSON.parse(d));}}}catch{}})();
  await new Promise(r=>setTimeout(r,300));const c2=m2.find(x=>x.type==='hello').clientId;
  await fetch(base+'/api/msg?c='+c2,{method:'POST',headers:H,body:JSON.stringify({type:'openSession',provider:'claude',id:sid})});
  await new Promise(r=>setTimeout(r,500));const s2=m2.find(x=>x.type==='sessionSelected');
  ok(s2&&s2.events.filter(e=>e.type==='user_message').length===8,'client thứ 2 mở session thấy đủ 8 tin người dùng (có '+(s2?s2.events.filter(e=>e.type==='user_message').length:0)+')');
  {for(let i=0;i<30;i++){take();await post({type:'sendPrompt',text:'pg'+i});await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='done')}
    take();await post({type:'openSession',provider:'claude',id:sid});const s0=await waitFor(x=>x.type==='sessionSelected');
    take();await post({type:'loadOlder'});const o=await waitFor(x=>x.type==='olderEvents');
    const pg=evs=>evs.filter(e=>e.type==='user_message'&&/^pg\d+$/.test(e.text)).map(e=>+e.text.slice(2));
    const all=pg(o.events).concat(pg(s0.events));
    ok(s0.older>0&&s0.events.length<=80&&o.older<s0.older&&!msgs.some(x=>x.type==='sessionSelected'),'loadOlder → chỉ gửi trang trước (olderEvents), không gửi lại cả đuôi');
    ok(all.length===new Set(all).size&&all.every((n,i)=>i===0||n===all[i-1]+1),'trang cũ nối liền đuôi: không trùng, không hổng')}
  rd2.cancel().catch(()=>{});
  // ---------- thao tác session / project ----------
  take();await post({type:'renameSession',provider:'claude',id:sid,name:'  Tên   mới '});const rn=await waitFor(x=>x.type==='sessionUpdated'&&x.session.name);
  // sessionsChanged đi SAU sessionUpdated: SSE nén flush từng frame nên hai tin không chắc tới cùng một lần đọc.
  ok(rn.session.name==='Tên mới'&&!!(await waitFor(x=>x.type==='sessionsChanged').catch(()=>null)),'renameSession → name gọn khoảng trắng + sessionsChanged');
  take();await post({type:'sendPrompt',text:'after rename'});await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='done');
  ok(msgs.filter(x=>x.type==='sessionUpdated').every(x=>x.session.name==='Tên mới'),'lượt mới không lật tên về cũ');
  const lim=await (await fetch(base+'/api/sessions?limit=1',{headers:H})).json();ok(lim.sessions.length===1&&lim.total>=1,'/api/sessions?limit=1 + total');
  const proj2=path.join(tmp,'proj2');fs.mkdirSync(proj2);
  take();await post({type:'addWorkspace',name:'W2'});const wa=await waitFor(x=>x.type==='workspaceAdded');
  await post({type:'addProject',workspaceId:wa.workspace.id,path:proj2});const pa=await waitFor(x=>x.type==='projectAdded');ok(pa.project.rootPath===fs.realpathSync(proj2),'addProject → realpath');
  await post({type:'addProject',workspaceId:wa.workspace.id,path:proj2});const dup=await waitFor(x=>x.type==='error'&&/already exists/.test(x.message));ok(!!dup,'thêm trùng project → lỗi');
  await post({type:'renameWorkspace',workspaceId:wa.workspace.id,name:'W3'});await new Promise(r=>setTimeout(r,200));
  let st2=await (await fetch(base+'/api/sessions',{headers:H})).json();ok(st2.workspaces.some(w=>w.name==='W3')&&st2.projects.some(p=>p.id===pa.project.id),'renameWorkspace + project có trong list');
  await post({type:'removeProject',projectId:pa.project.id});await new Promise(r=>setTimeout(r,200));
  st2=await (await fetch(base+'/api/sessions',{headers:H})).json();ok(!st2.projects.some(p=>p.id===pa.project.id),'removeProject');
  ok(JSON.parse(fs.readFileSync(path.join(data,'devhub','workspaces.json'),'utf8')).workspaces.some(w=>w.name==='W3'),'workspaces.json ghi xuống đĩa');
  take();await post({type:'openProject',projectId:'p1',provider:'codex'});const oc=await waitFor(x=>x.type==='draftSelected');ok(oc.draft.provider==='codex','openProject kèm provider codex');
  await post({type:'openSession',provider:'claude',id:sid});await waitFor(x=>x.type==='sessionSelected');
  take();await post({type:'sendPrompt',text:'slow stop from list'});await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='running');
  await post({type:'stopSession',provider:'claude',id:sid});ok(!!await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='cancelled'),'stopSession từ drawer → cancelled');
  await new Promise(r=>setTimeout(r,1500));
  // ---------- chip git ----------
  take();
  await post({type:'openProject',projectId:'p1'});await waitFor(x=>x.type==='draftSelected');await new Promise(r=>setTimeout(r,500));
  ok(msgs.some(x=>x.type==='scm')&&msgs.filter(x=>x.type==='scm').every(x=>!x.status),'project chưa phải repo → chip ẩn');
  const {execFileSync}=require('child_process');const g=(...a)=>execFileSync('git',['-C',proj,'-c','user.email=t@t','-c','user.name=t',...a]);
  g('init','-q','-b','main');fs.writeFileSync(path.join(proj,'a.txt'),'1\n2\n');g('add','.');g('commit','-qm','x');
  fs.writeFileSync(path.join(proj,'a.txt'),'1\nhai\n3\n');fs.writeFileSync(path.join(proj,'tệp mới.txt'),'x');
  take();await post({type:'openProject',projectId:'p1'});
  const scm=await waitFor(x=>x.type==='scm'&&x.status&&x.status.branch);
  ok(scm.status.branch==='main'&&scm.status.files===2&&scm.status.added===2&&scm.status.removed===1&&scm.status.untracked===1,'repo bẩn → chip: main, 2 file, +2 −1, 1 untracked');
  ok(scm.status.changes.some(c=>c.path==='tệp mới.txt'&&c.untracked),'tên file tiếng Việt không bị escape');
  // ---------- agents ----------
  let ag=await (await fetch(base+'/api/agents',{headers:H})).json();ok(ag.agents.length===1&&ag.agents[0].running===false&&ag.agents[0].detail==='not running','/api/agents: bot dừng');
  take();await post({type:'agentAction',name:'bot',verb:'start'});let ad=await waitFor(x=>x.type==='agentDone');
  ok(ad.ok&&ad.status.running&&/pid=1/.test(ad.status.detail),'agentAction start → status running');
  take();await post({type:'agentAction',name:'bot',verb:'logs'});ad=await waitFor(x=>x.type==='agentDone',10000);
  ok(ad.verb==='logs'&&ad.output==='line1\nline2','logs kiểu tail -f: chụp rồi cắt, process không treo');
  take();await post({type:'agentAction',name:'bot',verb:'restart'});ad=await waitFor(x=>x.type==='agentDone');ok(ad.ok&&ad.verb==='stop+start'&&ad.status.running,'restart = stop rồi start');
  take();await post({type:'agentAction',name:'nope',verb:'start'});ok(!!await waitFor(x=>x.type==='error'&&/Unknown agent/.test(x.message)),'tên lạ → từ chối (lệnh chỉ lấy từ config)');
  const th=await (await fetch(base+'/api/agents/threads?name=bot&limit=5',{headers:H})).json();
  ok(th.threads.length===2&&th.threads[0].id==='2.2'&&th.threads[0].title==='review PR 9'&&th.threads[0].at===1700000500000&&th.threads[1].title==='old one'&&th.names.C2==='#general','threads: đúng DB (không vớ bak-0.db), sort mới nhất, title từ message JSON');
  // ---------- quota ----------
  ok((await fetch(base+'/api/quota')).status===401,'/api/quota cần cookie');
  take();const q0=await (await fetch(base+'/api/quota?refresh=1',{headers:H})).json();ok(q0.accounts.every(a=>a.busy)&&q0.accounts.map(a=>a.id).slice(0,2).join()==='claude,codex','quota: trả ngay danh sách acc, đang hỏi');
  const qd=(await waitFor(x=>x.type==='quotaChanged'&&x.quota.accounts.every(a=>!a.busy),20000)).quota.accounts,qa=n=>qd.find(a=>a.id===n);
  ok(qa('claude').groups[0].h5.left===62&&qa('claude').groups[0].d7.left===5&&qa('claude').plan==='team','quota Claude: % còn lại từ get_usage');
  ok(qa('codex').groups[0].d7.left===0&&qa('codex').groups[0].h5.left===99,'quota Codex: account/rateLimits/read');
  ok(qa('cmd:Table').groups[0].d7.left===80&&qa('cmd:Units').text==='192 units'&&qa('cmd:Bad').error==='not logged in','quota lệnh ngoài: bảng, chữ, lỗi');
  ok((await (await fetch(base+'/api/quota?refresh=1',{headers:H})).json()).accounts.every(a=>!a.busy),'quota: mở lại trong một phút không hỏi nữa');
  ok(JSON.parse(fs.readFileSync(path.join(data,'devhub','quota.json'),'utf8')).claude.groups[0].h5.left===62,'quota.json giữ số lần cuối');
  // ---------- ports ----------
  const net=require('net');const lsrv=net.createServer();await new Promise(r=>lsrv.listen(0,'127.0.0.1',r));const lport=lsrv.address().port;
  const pg=await (await fetch(base+'/api/ports',{headers:H})).json();const mine=pg.groups.flatMap(g=>g.procs).find(p=>p.pid===process.pid);
  ok(mine&&mine.ports.includes(lport),'/api/ports thấy cổng đang LISTEN của process này (:'+lport+')');
  take();await post({type:'pinPort',port:lport,on:true});await waitFor(x=>x.type==='portsChanged');
  const pg2=await (await fetch(base+'/api/ports',{headers:H})).json();ok(pg2.groups[0].pinned&&pg2.groups[0].procs.some(p=>p.ports.includes(lport)),'ghim → nhóm Pinned ở đầu');
  ok(JSON.parse(fs.readFileSync(path.join(data,'devhub','ports.json'),'utf8')).includes(lport),'ports.json lưu cổng ghim');
  take();await post({type:'killPort',pid:process.pid,port:lport+1});const kerr=await waitFor(x=>x.type==='error'&&/no longer listening/.test(x.message));ok(!!kerr,'kill pid không giữ đúng cổng → từ chối');
  const victim=spawn(process.execPath,['-e',"require('net').createServer().listen(0,'127.0.0.1',function(){console.log(this.address().port)})"]);
  const vport=await new Promise(r=>victim.stdout.once('data',d=>r(Number(String(d).trim()))));await new Promise(r=>setTimeout(r,300));
  take();await post({type:'killPort',pid:victim.pid,port:vport});const kd=await waitFor(x=>x.type==='portKilled');ok(kd.alive===false&&victim.exitCode!==0,'killPort → process giữ cổng chết');
  lsrv.close();
  // ---------- Codex ----------
  take();await post({type:'setProvider',provider:'codex'});const cd=await waitFor(x=>x.type==='draftSelected');ok(cd.draft.provider==='codex','setProvider codex → draft codex');
  const cm=await (await fetch(base+'/api/choices?kind=model&c='+c,{headers:H})).json();ok(cm.items.some(i=>i.value==='fake-1'&&i.label==='Fake One'),'model Codex lấy từ `codex debug models`');
  await post({type:'setOption',kind:'model',value:'fake-1'});await waitFor(x=>x.type==='optionsChanged'&&x.model==='fake-1');
  const ce=await (await fetch(base+'/api/choices?kind=effort&c='+c,{headers:H})).json();ok(ce.items.map(i=>i.value).join()==='low,ultra','effort theo model đang chọn');
  take();await post({type:'sendPrompt',text:'hi codex'});
  const csel=await waitFor(x=>x.type==='sessionSelected');ok(csel.session.provider==='codex'&&csel.session.nativeSessionId.startsWith('pending:'),'lượt đầu Codex: id pending:');
  const rk=await waitFor(x=>x.type==='sessionUpdated'&&x.session.provider==='codex'&&!x.session.nativeSessionId.startsWith('pending:'));const cid=rk.session.nativeSessionId;ok(true,'thread.started → rekey sang '+cid);
  await waitFor(x=>x.type==='event'&&x.event.type==='assistant_message'&&x.event.text==='echo: hi codex');ok(true,'assistant_message của Codex tới client');
  const cdone=await waitFor(x=>x.type==='sessionUpdated'&&x.session.nativeSessionId===cid&&x.session.status==='done'&&x.session.usage&&x.session.usage.contextUsedTokens===5000);
  ok(cdone.session.usage.inputTokens===7&&cdone.session.usage.contextWindowTokens===400000,'xong lượt: bộ đếm + context từ rollout');
  const codexLog=()=>fs.readFileSync(clog,'utf8').trim().split('\n').map(JSON.parse);
  const start=codexLog().find(x=>x.method==='thread/start');
  ok(start.params.model==='fake-1'&&start.params.approvalPolicy==='never'&&start.params.sandbox==='workspace-write'&&
    start.params.config['sandbox_workspace_write.writable_roots'].length===1,'thread/start giữ model, sandbox, approval và writableRoots');
  const parts=msgs.filter(x=>x.type==='event').map(x=>x.event);
  ok(parts.findIndex(e=>e.type==='assistant_delta')>=0&&parts.findIndex(e=>e.type==='assistant_delta')<parts.findIndex(e=>e.type==='assistant_message'),'chữ đầu tới trước khi kết thúc message');
  take();await post({type:'sendPrompt',text:'second retry'});const second=await waitFor(x=>x.type==='sessionUpdated'&&x.session.nativeSessionId===cid&&x.session.status==='done');
  const turns=codexLog().filter(x=>x.method==='turn/start');
  ok(turns.length===2&&turns.every(x=>x.pid===start.pid&&x.params.threadId===cid)&&second.session.usage.inputTokens===14,'lượt 2 dùng cùng process/thread, usage không cộng trùng');
  ok(msgs.some(x=>x.type==='event'&&x.event.type==='warning')&&!msgs.some(x=>x.type==='event'&&x.event.type==='error'),'`error` có retry chỉ là warning, lượt vẫn done');
  take();await post({type:'sendPrompt',text:'please fail'});const cf=await waitFor(x=>x.type==='sessionUpdated'&&x.session.nativeSessionId===cid&&x.session.status==='failed');
  ok(!!cf&&msgs.some(x=>x.type==='event'&&x.event.type==='error'&&x.event.message==='model exploded'),'turn.failed → failed + đúng thông điệp');
  take();await post({type:'sendPrompt',text:'slow stop me'});await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='running');
  await new Promise(r=>setTimeout(r,300));await post({type:'cancel'});await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='cancelled');
  await new Promise(r=>setTimeout(r,1500));ok(!msgs.some(x=>x.type==='event'&&x.event.type==='error'),'Stop Codex → cancelled, không lỗi "exited" thừa');
  const st=(await (await fetch(base+'/api/sessions',{headers:H})).json()).sessions.find(s=>s.nativeSessionId===cid);ok(st&&st.status==='cancelled','sau khi process chết vẫn là cancelled');
  take();await post({type:'sendPrompt',text:'draw a cat'});const img=await waitFor(x=>x.type==='event'&&x.event.type==='assistant_image');
  ok(img.event.src.startsWith('/api/file?p='),'ảnh sinh trong lượt → assistant_image qua /api/file');
  ok((await fetch(base+img.event.src,{headers:H})).status===200,'/api/file phục vụ ảnh Codex');
  await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='done');
  const resumed=codexLog().filter(x=>x.method==='thread/resume').pop();
  ok(resumed&&resumed.params.threadId===cid&&resumed.pid!==start.pid,'resume đúng hội thoại sau khi dừng');
  take();await post({type:'compact'});const cc=await waitFor(x=>x.type==='event'&&x.event.type==='tool_completed'&&x.event.tool==='Compact');
  ok(cc.event.summary==='5000 → 1234 tokens','compact qua app-server: '+cc.event.summary);
  await new Promise(r=>setTimeout(r,300));
  const after=(await (await fetch(base+'/api/sessions',{headers:H})).json()).sessions.find(s=>s.nativeSessionId===cid);ok(after.usage.contextUsedTokens===1234,'context sau nén = 1234');
  const r3=await fetch(base+'/api/stream',{headers:H});const rd3=r3.body.getReader();let b3='';const m3=[];
  (async()=>{try{while(true){const {value,done}=await rd3.read();if(done)break;b3+=Buffer.from(value).toString();let i;while((i=b3.indexOf('\n\n'))>=0){const fr=b3.slice(0,i);b3=b3.slice(i+2);const d=fr.split('\n').filter(l=>l.startsWith('data:')).map(l=>l.slice(5).replace(/^ /,'')).join('\n');if(d)m3.push(JSON.parse(d));}}}catch{}})();
  await new Promise(r=>setTimeout(r,300));const c3=m3.find(x=>x.type==='hello').clientId;
  await fetch(base+'/api/msg?c='+c3,{method:'POST',headers:H,body:JSON.stringify({type:'openSession',provider:'codex',id:csel.session.nativeSessionId})});
  await new Promise(r=>setTimeout(r,500));const s3=m3.find(x=>x.type==='sessionSelected');
  ok(s3&&s3.session.nativeSessionId===cid,'mở theo id pending: cũ → alias sang id thật');
  rd3.cancel().catch(()=>{});
  // ---------- trần lượt theo acc (maxConcurrentTurns mặc định 4) ----------
  {const sleep=ms=>new Promise(r=>setTimeout(r,ms));
   const fill=async tag=>{for(let i=0;i<4;i++){take();await post({type:'openProject',projectId:'p1'});await waitFor(x=>x.type==='draftSelected');await post({type:'sendPrompt',text:'slow '+tag+i});await waitFor(x=>x.type==='sessionSelected');}};
   const doneTitled=async t=>{for(let i=0;i<100;i++){const ss=(await (await fetch(base+'/api/sessions',{headers:H})).json()).sessions;if(ss.some(s=>s.title===t&&s.status==='done'))return true;await sleep(100);}return false;};
   await fill('a');take();await post({type:'openProject',projectId:'p1'});await waitFor(x=>x.type==='draftSelected');
   await post({type:'sendPrompt',text:'fifth'});const wq=await waitFor(x=>x.type==='queue'&&x.items.length===1);
   ok(/already has 4 turns/.test(wq.waiting||'')&&wq.items[0].text==='fifth'&&!msgs.some(x=>x.type==='error'),'claude đủ 4 lượt → chat thứ 5 xếp hàng chờ, không báo lỗi');
   take();await post({type:'openProject',projectId:'p1',provider:'codex'});await waitFor(x=>x.type==='draftSelected');await post({type:'sendPrompt',text:'codex free'});
   ok(!!await waitFor(x=>x.type==='sessionUpdated'&&x.session.provider==='codex'&&x.session.status==='done'),'codex là acc khác → chạy ngay dù claude đầy');
   ok(await doneTitled('fifth'),'có slot → chat thứ 5 tự chạy dù tab đã chuyển đi');
   await fill('b');take();await post({type:'openProject',projectId:'p1'});await waitFor(x=>x.type==='draftSelected');
   await post({type:'sendPrompt',text:'sixth'});await waitFor(x=>x.type==='queue'&&x.items.length===1&&x.waiting);
   const sel=await waitFor(x=>x.type==='sessionSelected'&&x.session.title==='sixth',8000);ok(!!sel,'tab vẫn đứng ở draft → tự chuyển sang chat vừa được chạy');
   ok(await doneTitled('sixth'),'chat chờ chạy xong');}
  // ---------- VPN ----------
  let vp=await (await fetch(base+'/api/vpn',{headers:H})).json();ok(vp.vpn.length===1&&vp.vpn[0].connected===false,'/api/vpn: office down');
  take();await post({type:'vpnUp',name:'office',otp:'12; rm -rf ~'});ok(!!await waitFor(x=>x.type==='error'&&/OTP/.test(x.message)),'OTP không phải số → từ chối trước khi chạy shell');
  take();await post({type:'vpnUp',name:'office',otp:'123456'});let vd=await waitFor(x=>x.type==='vpnDone');
  ok(vd.ok&&vd.status.connected&&vd.status.detail==='10.8.0.6'&&fs.readFileSync(path.join(tmp,'otp'),'utf8')==='123456','vpnUp: {otp} thay vào lệnh, status ra IP');
  ok(/dns broken/.test(vd.warning||''),'check hỏng sau khi bật → cảnh báo mạng');
  take();await post({type:'vpnDown',name:'office'});vd=await waitFor(x=>x.type==='vpnDone');ok(vd.ok&&!vd.status.connected,'vpnDown → down');
  // ---------- 2FA ----------
  const crypto=require('crypto');const SECRET='JBSWY3DPEHPK3PXP';
  const b32=s=>{let bits='';for(const ch of s)bits+='ABCDEFGHIJKLMNOPQRSTUVWXYZ234567'.indexOf(ch).toString(2).padStart(5,'0');return Buffer.from(bits.match(/.{8}/g).map(b=>parseInt(b,2)));};
  const ref=t=>{const m=Buffer.alloc(8);m.writeUInt32BE(Math.floor(t/30),4);const h=crypto.createHmac('sha1',b32(SECRET)).update(m).digest();const o=h[19]&15;return String(((h[o]&127)<<24|h[o+1]<<16|h[o+2]<<8|h[o+3])%1e6).padStart(6,'0');};
  take();await post({type:'totpAdd',uri:'otpauth://totp/Office:anh?secret='+SECRET+'&issuer=Office',name:''});await waitFor(x=>x.type==='totpChanged');
  const tp=await (await fetch(base+'/api/totp',{headers:H})).json();const now=Math.floor(Date.now()/1000);
  ok(tp.entries.length===1&&tp.entries[0].name==='Office · anh'&&[ref(now),ref(now-1)].includes(tp.entries[0].code)&&!JSON.stringify(tp).includes(SECRET),'2FA: mã khớp HMAC tính độc lập, secret không lộ ra API');
  ok((fs.statSync(path.join(data,'devhub','totp.json')).mode&0o777)===0o600,'totp.json quyền 0600');
  take();await post({type:'totpAdd',uri:'otpauth://hotp/x?secret=JBSWY3DP'});ok(!!await waitFor(x=>x.type==='error'&&/HOTP/.test(x.message)),'HOTP → từ chối');
  take();await post({type:'totpRemove',index:0,name:'khác'});ok(!!await waitFor(x=>x.type==='error'&&/changed/.test(x.message)),'xoá theo chỉ số cũ (tên lệch) → từ chối');
  take();await post({type:'totpRemove',index:0,name:'Office · anh'});await waitFor(x=>x.type==='totpChanged');ok((await (await fetch(base+'/api/totp',{headers:H})).json()).entries.length===0,'xoá 2FA');
  // ---------- đăng xuất thiết bị khác ----------
  const r4=await fetch(base+'/api/stream',{headers:H});const rd4=r4.body.getReader();let closed=false;(async()=>{try{while(true){const {done}=await rd4.read();if(done)break;}}catch{}closed=true;})();
  await new Promise(r=>setTimeout(r,300));
  // Đặt tên sau lượt: transcript thật do CLI ghi, ở đây ghi tay rồi cho app quét lại.
  {const lab='11111111-2222-4333-8444-555555555555',dir=path.join(tmp,'claude','projects','lab');fs.mkdirSync(dir,{recursive:true});const now=new Date().toISOString();
   const row=(type,t)=>JSON.stringify({type,sessionId:lab,cwd:proj,timestamp:now,message:{role:type,id:'m'+Math.random(),content:[{type:'text',text:t}]}})+'\n';
   const tf=path.join(dir,lab+'.jsonl');fs.writeFileSync(tf,row('user','dọn ổ đĩa giúp')+row('assistant','Xoá luôn nhé?'));
   const find=async()=>(await (await fetch(base+'/api/sessions?slim=1&limit=500',{headers:H})).json()).sessions.find(x=>x.nativeSessionId===lab);
   const until=async(f,ms=15000)=>{for(let t=0;t<ms;t+=200){const x=await find();if(x&&f(x))return x;await new Promise(r=>setTimeout(r,200));}return null;};
   await post({type:'refreshHistory'});ok(!!await until(x=>x.status==='imported'),'chat ngoài app được quét vào danh sách');
   take();await post({type:'openSession',provider:'claude',id:lab});await waitFor(x=>x.type==='sessionSelected');
   await post({type:'sendPrompt',text:'lab one'});await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='done');
   const a=await until(x=>x.note);ok(a&&a.note.name==='Việc lab-model'&&a.note.need===true&&a.note.line==='chưa có tên cũ','xong lượt: có tên, có dòng tình trạng, tin cuối là câu hỏi → need');
   {const u=await waitFor(x=>x.type==='sessionUpdated'&&x.session.nativeSessionId===lab&&x.session.note&&x.session.note.done);ok(u.session.note.done==='xong rồi'&&u.session.note.left==='còn nữa'&&u.session.note.reply[0]==='gửi cả hai','tab đang mở nhận tóm tắt lượt vừa xong');}
   await post({type:'clearNeed',provider:'claude',id:lab});const b=await until(x=>!x.note.need);ok(b&&b.note.name==='Việc lab-model','clearNeed: hết đợi, tên giữ nguyên');
   fs.appendFileSync(tf,row('user','ừ')+row('assistant','Đã xoá xong.'));
   take();await post({type:'sendPrompt',text:'slow lab two'});{const u=await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='running');ok(!u.session.note.done&&!u.session.note.reply&&u.session.note.name==='Việc lab-model','lượt mới chạy: tóm tắt cũ bị bỏ, tên còn');}await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='done');
   const d=await until(x=>x.note.line==='có tên cũ');ok(d&&d.note.need===false,'lượt sau: gửi kèm tên cũ, tin cuối không hỏi → không need');
  }
  const rot=await fetch(base+'/api/rotate-token?c='+c,{method:'POST',headers:H});const nc=(rot.headers.get('set-cookie')||'').split(';')[0];
  await new Promise(r=>setTimeout(r,500));
  ok(rot.status===204&&nc&&nc!==H.cookie,'rotate → 204 + cookie mới cho máy bấm');
  ok((await fetch(base+'/api/sessions',{headers:H})).status===401&&(await fetch(base+'/api/sessions',{headers:{cookie:nc}})).status===200,'cookie cũ → 401, cookie mới dùng được');
  ok(closed,'SSE của client khác bị cắt');
  ok(fs.readFileSync(path.join(data,'devhub','mobile-token'),'utf8')===nc.split('=')[1]&&(fs.statSync(path.join(data,'devhub','mobile-token')).mode&0o777)===0o600,'token mới ghi xuống file 0600 (sống qua restart)');
  // ---------- hàng chờ sống qua restart ----------
  const H2={cookie:nc};const post2=m=>fetch(base+'/api/msg?c='+c,{method:'POST',headers:H2,body:JSON.stringify({...m,__id:'t'+(++seq)})});
  await post2({type:'openSession',provider:'claude',id:sid});await waitFor(x=>x.type==='sessionSelected'&&x.session.nativeSessionId===sid);
  take();await post2({type:'sendPrompt',text:'slow before restart'});await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='running');
  await post2({type:'sendPrompt',text:'left in queue'});await waitFor(x=>x.type==='queue'&&x.items.length===1);
  await new Promise(r=>setTimeout(r,1500));
  ok(/left in queue/.test(fs.readFileSync(path.join(data,'devhub','queues.json'),'utf8')),'tin trong hàng chờ ghi xuống queues.json');
  // Con đã thoát mà không ai wait = zombie treo tới khi app tắt (app thật chạy nhiều ngày).
  const zomb=require('child_process').execSync('ps -axo ppid=,stat=').toString().split('\n').filter(l=>{const [pp,st]=l.trim().split(/\s+/);return +pp===srv.pid&&/^Z/.test(st||'');});
  ok(zomb.length===0,'không có process con zombie ('+zomb.length+')');
}catch(e){ok(false,'lỗi: '+(e.stack||e));console.log('  error gần nhất:',JSON.stringify(msgs.filter(x=>x.type==='error'||x.event?.type==='error').slice(-3)));}
  srv.kill('SIGINT');await new Promise(r=>srv.on('exit',r));
  const saved=JSON.parse(fs.readFileSync(path.join(data,'devhub','sessions.json'),'utf8'));
  const sc=saved.sessions.filter(s=>s.provider==='claude'&&s.nativeSessionId===firstSid);ok(sc.length===1&&sc[0].model==='sonnet','tắt app → sessions.json đã ghi (model sonnet)');
  const live=require('child_process').execSync('ps -axo pid=,command=').toString().split('\n').filter(l=>(l.includes(fake)||l.includes(fakeCodex))&&!l.includes('ps -axo'));
  ok(live.length===0,'không còn process CLI giả nào sau khi tắt ('+live.length+')');
  // Mở lại app: tin chưa gửi hiện thành cảnh báo khi mở session, không tự chạy.
  try{
    const srv2=spawn(bin,['--headless','--port','0'],{env:{...process.env,DEVHUB_DATA_DIR:data,CLAUDE_CONFIG_DIR:path.join(tmp,'claude'),FAKE_LOG:log,FAKE_CODEX_LOG:clog}});
    const base2=await portOf(srv2);
    const lg=await fetch(base2+'/api/login',{method:'POST',body:JSON.stringify({code:'1234'})});const H3={cookie:lg.headers.get('set-cookie').split(';')[0]};
    const r5=await fetch(base2+'/api/stream',{headers:H3});const rd5=r5.body.getReader();let b5='';const m5=[];
    (async()=>{try{while(true){const {value,done}=await rd5.read();if(done)break;b5+=Buffer.from(value).toString();let i;while((i=b5.indexOf('\n\n'))>=0){const fr=b5.slice(0,i);b5=b5.slice(i+2);const d=fr.split('\n').filter(l=>l.startsWith('data:')).map(l=>l.slice(5).replace(/^ /,'')).join('\n');if(d)m5.push(JSON.parse(d));}}}catch{}})();
    await new Promise(r=>setTimeout(r,300));const c5=m5.find(x=>x.type==='hello').clientId;const spawnsBefore=fs.readFileSync(log,'utf8').trim().split('\n').length;
    await fetch(base2+'/api/msg?c='+c5,{method:'POST',headers:H3,body:JSON.stringify({type:'openSession',provider:'claude',id:sc[0].nativeSessionId})});
    for(let t=0;t<30&&!m5.some(x=>x.type==='event'&&x.event.type==='warning');t++)await new Promise(r=>setTimeout(r,100));
    const w=m5.find(x=>x.type==='event'&&x.event.type==='warning');
    ok(w&&/never sent/.test(w.event.message)&&/left in queue/.test(w.event.message),'mở lại app: tin chưa gửi hiện thành cảnh báo');
    await new Promise(r=>setTimeout(r,1500));
    ok(fs.readFileSync(log,'utf8').trim().split('\n').length===spawnsBefore&&!m5.some(x=>x.type==='queue'&&x.items.length),'không tự xếp lại / tự chạy');
    ok(!fs.existsSync(path.join(data,'devhub','queues.json'))||!/left in queue/.test(fs.readFileSync(path.join(data,'devhub','queues.json'),'utf8')),'báo xong thì xoá khỏi queues.json');
    rd5.cancel().catch(()=>{});srv2.kill('SIGINT');await new Promise(r=>srv2.on('exit',r));
  }catch(e){ok(false,'restart: '+(e.stack||e));}
  console.log(fails?`FAIL ${fails}`:'ALL OK');fs.rmSync(tmp,{recursive:true,force:true});process.exit(fails?1:0);
})();
