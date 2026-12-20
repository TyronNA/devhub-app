// Smoke Windows: binary thật (--headless) + claude giả, chỉ phủ những đường riêng của Windows (src/sys.rs): CLI npm
// dạng `.cmd` tìm qua PATHEXT, lệnh chạy qua PowerShell, đường dẫn `C:\…`, netstat/tasklist, taskkill cả cây.
// run.js vẫn là bộ đầy đủ (Unix). Chạy: node tests/e2e/smoke-windows.js target\debug\devhub.exe
const {spawn,execFileSync}=require('child_process');const fs=require('fs');const os=require('os');const path=require('path');
const bin=path.resolve(process.argv[2]||'target/debug/devhub.exe');
// .native: TEMP của runner là tên 8.3 (RUNNER~1); bản JS của realpathSync không mở rộng, PowerShell thì có.
const tmp=fs.realpathSync.native(fs.mkdtempSync(path.join(os.tmpdir(),'devhub-win-')));const data=path.join(tmp,'data');const proj=path.join(tmp,'proj');const bdir=path.join(tmp,'bin');
for(const d of [path.join(data,'devhub'),proj,bdir,path.join(tmp,'claude')])fs.mkdirSync(d,{recursive:true});
const log=path.join(tmp,'fake.log');
// Tên trần `fake-claude` trong config: chỉ tìm ra được nếu app tự dò PATHEXT (CreateProcess chỉ thêm .exe).
fs.writeFileSync(path.join(bdir,'fake-claude.cmd'),`@echo off\r\nnode "${path.join(__dirname,'fake-claude.js')}" %*\r\n`);
fs.writeFileSync(path.join(data,'config.json'),JSON.stringify({passcode:'1234',port:0,defaultProject:'proj',cliUpdateCheck:false,notify:'always',
  claude:{executable:'fake-claude',model:'',effort:'',appendSystemPrompt:'',autoCompact:''}}));
fs.writeFileSync(path.join(data,'devhub','workspaces.json'),JSON.stringify({version:1,workspaces:[{id:'w1',name:'W',createdAt:1,updatedAt:1}],projects:[{id:'p1',workspaceId:'w1',name:'proj',rootPath:proj,createdAt:1,updatedAt:1}]}));
fs.writeFileSync(path.join(data,'devhub','sessions.json'),JSON.stringify({version:1,sessions:[]}));
let fails=0;const ok=(c,m)=>{console.log((c?'OK   ':'FAIL ')+m);if(!c)fails++;};
const alive=pid=>execFileSync('tasklist',['/FI',`PID eq ${pid}`,'/NH','/FO','CSV']).toString().includes(`"${pid}"`);
const srv=spawn(bin,['--headless','--port','0'],{env:{...process.env,PATH:bdir+path.delimiter+process.env.PATH,DEVHUB_DATA_DIR:data,CLAUDE_CONFIG_DIR:path.join(tmp,'claude'),FAKE_LOG:log}});
srv.stderr.on('data',d=>process.stderr.write(d));
let base;const ready=new Promise(r=>srv.stderr.on('data',d=>{const m=/http:\/\/127\.0\.0\.1:(\d+)/.exec(String(d));if(m&&!base){base='http://127.0.0.1:'+m[1];r();}}));
const msgs=[];let waiters=[];
function waitFor(pred,ms=15000){const hit=msgs.find(pred);if(hit)return Promise.resolve(hit);return new Promise((res,rej)=>{const t=setTimeout(()=>rej(new Error('timeout: '+pred)),ms);waiters.push({pred,res:x=>{clearTimeout(t);res(x);}});});}
const take=()=>{msgs.length=0;};
(async()=>{try{
  // Exe chết lúc nạp (vd thiếu DLL: 0xC0000135) thì không in gì ⇒ báo exit code thay vì chờ hết giờ.
  const died=new Promise((_,j)=>{srv.on('exit',c=>j(new Error('server thoát, code '+c+' (0x'+((c>>>0).toString(16))+')')));srv.on('error',e=>j(e));});
  await Promise.race([ready,died,new Promise((_,j)=>setTimeout(()=>j(new Error('server không lên trong 20 s')),20000))]);
  const lg=await fetch(base+'/api/login',{method:'POST',body:JSON.stringify({code:'1234'})});ok(lg.status===204,'login');
  const H={cookie:lg.headers.get('set-cookie').split(';')[0]};
  const res=await fetch(base+'/api/stream',{headers:H});const rd=res.body.getReader();let sb='';
  (async()=>{try{while(true){const {value,done}=await rd.read();if(done)break;sb+=Buffer.from(value).toString();let i;while((i=sb.indexOf('\n\n'))>=0){const fr=sb.slice(0,i);sb=sb.slice(i+2);
    const d=fr.split('\n').filter(l=>l.startsWith('data:')).map(l=>l.slice(5).replace(/^ /,'')).join('\n');if(!d)continue;const x=JSON.parse(d);msgs.push(x);waiters=waiters.filter(w=>{if(w.pred(x)){w.res(x);return false;}return true;});}}}catch{}})();
  const c=(await waitFor(x=>x.type==='hello')).clientId;let seq=0;
  const post=m=>fetch(base+'/api/msg?c='+c,{method:'POST',headers:H,body:JSON.stringify({...m,__id:'t'+(++seq)})});
  await post({type:'ready'});await waitFor(x=>x.type==='draftSelected');
  await post({type:'openProject',projectId:'p1'});await waitFor(x=>x.type==='draftSelected');
  // PowerShell: cwd = root project, gộp stderr, exit≠0 ⇒ ok false.
  take();await post({type:'runCommand',cmd:'(Get-Location).Path; [Console]::Error.WriteLine("err-line"); exit 3'});const rc=await waitFor(x=>x.type==='commandDone',30000);
  ok(rc.output.toLowerCase().includes(proj.toLowerCase())&&rc.output.includes('err-line')&&rc.ok===false&&!rc.timedOut,'runCommand qua PowerShell: '+JSON.stringify(rc.output.slice(0,200)));
  // Lượt chat: claude giả là .cmd tìm qua PATHEXT.
  take();await post({type:'sendPrompt',text:'hello'});
  await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='done',30000);
  ok(msgs.some(x=>x.type==='event'&&x.event.type==='assistant_delta'&&x.event.text==='hello'),'lượt chat qua fake-claude.cmd');
  // Stop: taskkill /T phải giết cả node (cháu, dưới cmd.exe của .cmd).
  take();await post({type:'sendPrompt',text:'slow cancel me'});await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='running');
  const pid=JSON.parse(fs.readFileSync(log,'utf8').trim().split('\n').pop()).pid;
  await post({type:'cancel'});await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='cancelled');
  let gone=false;for(let i=0;i<30&&!gone;i++){gone=!alive(pid);if(!gone)await new Promise(r=>setTimeout(r,200));}
  ok(gone,'Stop → node của CLI giả chết theo cây (pid '+pid+')');
  // Đường dẫn Windows ở /api/text: trong project được, ngoài / có `..` bị chặn.
  {const b64=x=>Buffer.from(x).toString('base64url');const tx=x=>fetch(base+'/api/text?p='+b64(x),{headers:H});
   fs.writeFileSync(path.join(proj,'a.rs'),'fn main() {}\n');fs.writeFileSync(path.join(tmp,'outside.txt'),'nope');
   const ta=await tx(path.join(proj,'a.rs'));ok(ta.status===200&&(await ta.json()).text==='fn main() {}\n','/api/text: C:\\…\\a.rs trong project ('+ta.status+')');
   ok((await tx(path.join(tmp,'outside.txt'))).status===403,'/api/text: ngoài project → 403');
   ok((await tx(proj+'\\..\\outside.txt')).status===403,'/api/text: `..\\` → 403');}
  // netstat/tasklist: thấy cổng của process này; killPort giết được process giữ cổng.
  {const net=require('net');const l=net.createServer();await new Promise(r=>l.listen(0,'127.0.0.1',r));const lp=l.address().port;
   const pg=await (await fetch(base+'/api/ports',{headers:H})).json();const mine=pg.groups.flatMap(g=>g.procs).find(p=>p.pid===process.pid);
   ok(mine&&mine.ports.includes(lp)&&/node/i.test(mine.command),'/api/ports thấy :'+lp+' của node');l.close();
   const v=spawn(process.execPath,['-e',"require('net').createServer().listen(0,'127.0.0.1',function(){console.log(this.address().port)})"]);
   const vp=await new Promise(r=>v.stdout.once('data',d=>r(Number(String(d).trim()))));await new Promise(r=>setTimeout(r,300));
   take();await post({type:'killPort',pid:v.pid,port:vp,force:true});const kd=await waitFor(x=>x.type==='portKilled'||x.type==='error');
   ok(kd.type==='portKilled'&&kd.alive===false,'killPort → process giữ cổng chết ('+JSON.stringify(kd)+')');}
  rd.cancel().catch(()=>{});
}catch(e){ok(false,e.stack||String(e));}
  srv.kill();console.log(fails?`FAIL ${fails}`:'ALL OK');try{fs.rmSync(tmp,{recursive:true,force:true});}catch{}process.exit(fails?1:0);
})();
