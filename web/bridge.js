/**
 * Cầu nối cho web app mobile: giả lập API webview của VS Code để `chat.js` chạy nguyên xi.
 * Xuống dùng SSE, lên dùng POST. Phải nạp TRƯỚC `chat.js` — file đó gọi
 * `acquireVsCodeApi()` ngay dòng đầu.
 *
 * Ngoài transport, đây còn là chỗ duy nhất khác biệt về UI: mấy message `pick*` của webview
 * vốn mở QuickPick của workbench, trên điện thoại thì không có gì mở — nên chặn lại tại đây,
 * dựng sheet chọn, rồi gửi giá trị ĐÃ chọn cho server.
 */
(function(){
  // Cửa sổ app (Chromium/CEF, UA có DevHubDesk) không có window.ipc như wry: gửi qua window.open('devhub-ipc:…'),
  // phía Rust chặn ở on_before_popup. Điện thoại/trình duyệt thường không có UA này ⇒ không có ipc.
  if(!window.ipc&&/DevHubDesk/.test(navigator.userAgent))window.ipc={postMessage:function(m){window.open('devhub-ipc:'+m,'_blank');}};
  var clientId=null, outbox=[], sse=null, retry=0, restoring=null, restorePhase='', restoreProjectId=null;
  var lastProjectId=null;
  /** Session đang mở, dạng `provider|id` — chỉ dùng để tô dòng đang xem trong drawer. */
  var curSid=null;
  /** Bản git mới nhất server đẩy xuống — sheet 'Changed files' đọc từ đây. */
  var lastScm=null;
  var LAST='devhub.mobile.lastSession';

  function inbound(payload){ window.postMessage(payload,'*'); }

  var msgSeq=0;
  function POST(msg){
    if(msg&&typeof msg==='object'&&!msg.__id)msg.__id=Date.now().toString(36)+'-'+(++msgSeq)+'-'+Math.random().toString(36).slice(2,8);
    if(!clientId){outbox.push(msg);return;}
    fetch('/api/msg?c='+encodeURIComponent(clientId),{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(msg)})
      // 409 = server đã quên client này (restart/ngủ). Nối lại rồi gửi lại, đừng nuốt.
      .then(function(r){if(r.status===409){clientId=null;outbox.push(msg);connect();}})
      .catch(function(){clientId=null;outbox.push(msg);connect();});
  }
  function flush(){var q=outbox;outbox=[];for(var i=0;i<q.length;i++)POST(q[i]);}
  /**
   * Ống SSE chết mà không báo: iOS khoá màn hình/chuyển app là cắt socket, quay lại EventSource vẫn
   * OPEN. Lúc đó tin gửi đi vẫn TỚI server và chạy, nhưng phản hồi đổ vào ống chết ⇒ trông như "chưa
   * gửi" tới khi mở lại thread. Server ping 25 s/lần khi rảnh ⇒ 70 s im lặng là chết; trang vừa hiện
   * lại sau >10 s ẩn thì nối lại luôn, không chờ.
   */
  var lastIn=0,hiddenAt=0,DEAD_MS=70000;
  function revive(){clientId=null;connect();}
  setInterval(function(){if(sse&&!document.hidden&&Date.now()-lastIn>DEAD_MS)revive();},15000);
  // Chỉ màn cảm ứng: cửa sổ desktop ẩn (⌘H) rồi hiện lại không làm chết ống, mà nối lại thì
  // bước khôi phục mở lại session cũ — đang soạn chat mới là bị kéo đi.
  document.addEventListener('visibilitychange',function(){
    if(isDesk())return;
    if(document.hidden){hiddenAt=Date.now();return;}
    if(hiddenAt&&Date.now()-hiddenAt>10000)revive(); hiddenAt=0;
  });
  window.addEventListener('pageshow',function(e){if(e.persisted&&!isDesk())revive();});
  window.addEventListener('online',revive);
  function doneRestoring(){if(restoring)clearTimeout(restoring);restoring=null;restorePhase='';restoreProjectId=null;flush();}
  function rememberSession(session,project){
    if(project&&project.id)lastProjectId=project.id;
    var item={provider:session.provider,id:session.nativeSessionId};
    if(lastProjectId)item.projectId=lastProjectId;
    try{localStorage.setItem(LAST,JSON.stringify(item));}catch(e){}
  }
  /** Chat mới cũng phải nhớ: không thì lần nối lại kế (iOS ẩn app >10 s) khôi phục session cũ đè lên nháp. */
  function rememberDraft(d){
    if(!(d&&d.project&&d.project.id))return; lastProjectId=d.project.id;
    try{localStorage.setItem(LAST,JSON.stringify({draft:true,provider:d.provider||'claude',projectId:d.project.id}));}catch(e){}
  }

  function connect(){
    if(sse){try{sse.close();}catch(e){}}
    sse=new EventSource('/api/stream'); lastIn=Date.now();
    sse.onmessage=function(ev){
      lastIn=Date.now();
      var x; try{x=JSON.parse(ev.data);}catch(e){return;}
      if(x.type==='ping')return;
      if(x.type==='hello'){
        // Server đã lên bản khác mà trang vẫn chạy JS cũ (PWA chỉ nối lại SSE): nạp lại, một lần mỗi bản.
        var mine='';try{var meta=document.querySelector('meta[name="devhub-build"]');mine=meta?meta.getAttribute('content'):'';}catch(e){}
        if(x.build&&mine&&x.build!==mine){var tried='';try{tried=sessionStorage.getItem('devhub.reloadFor')||'';}catch(e){}
          if(tried!==x.build){try{sessionStorage.setItem('devhub.reloadFor',x.build);}catch(e){}location.reload();return;}}
        clientId=x.clientId; retry=0;
        // Client mới ở server là một tab trắng; gắn lại session cũ TRƯỚC khi xả outbox.
        var last=null; lastProjectId=null; try{last=JSON.parse(localStorage.getItem(LAST)||'null');}catch(e){}
        var asDraft=!!(last&&last.draft&&last.projectId);
        if(!asDraft&&!(last&&last.provider&&last.id)){flush();return;}
        // Chờ server xác nhận rồi mới xả: flush ngay là đua với chính openSession vừa gửi.
        if(restoring)clearTimeout(restoring);
        lastProjectId=last.projectId||null; restoreProjectId=lastProjectId; restorePhase=asDraft?'project':'session';
        restoring=setTimeout(doneRestoring,5000);
        POST(asDraft?{type:'openProject',projectId:last.projectId,provider:last.provider}:{type:'openSession',provider:last.provider,id:last.id});
        return;
      }
      if(restoring&&x.type==='error'){
        if(restorePhase==='session'&&restoreProjectId&&x.message==='That session is gone.'){
          restorePhase='project'; POST({type:'openProject',projectId:restoreProjectId}); return;
        }
        // Hết đường gắn lại: vẫn phải xả outbox. Bỏ qua là tin xếp lúc mất mạng nằm lại
        // tới lần reconnect sau mới bắn ra — trễ và sai ngữ cảnh hơn là báo lỗi ngay.
        doneRestoring();
      }
      if(restoring&&(x.type==='sessionSelected'||x.type==='draftSelected'||x.type==='empty'))doneRestoring();
      if(x.type==='sessionSelected'&&x.session){
        rememberSession(x.session,x.project);
      }
      if(x.type==='sessionUpdated'&&x.session){
        rememberSession(x.session);
      }
      if(x.type==='draftSelected')rememberDraft(x.draft);
      var xp=x.type==='draftSelected'?x.draft&&x.draft.project:x.type==='sessionSelected'?x.project:null; if(xp&&xp.rootPath)termRoot=xp.rootPath;
      if((x.type==='sessionSelected'||x.type==='sessionUpdated')&&x.session){var pk=curSid;curSid=x.session.provider+'|'+x.session.nativeSessionId;
        // Codex rekey `pending:` → id thật chỉ báo bằng sessionUpdated: đổi khoá tab theo, không thì tab cũ kẹt ⏳ còn bấm cây lại đẻ tab trùng.
        if(x.type==='sessionUpdated'&&pk&&pk!==curSid&&pk.indexOf(x.session.provider+'|pending:')===0)tabRekey(pk,curSid);}
      if(x.type==='draftSelected')curSid=null;
      if(x.type==='sessionSelected'||x.type==='draftSelected'||x.type==='sessionUpdated')markCurrent();
      if((x.type==='sessionSelected'||x.type==='sessionUpdated')&&x.session)tabUpsert(x.session,x.type==='sessionSelected');
      if(x.type==='draftSelected'){var dr=x.draft||{};tabDraft={provider:dr.provider||'claude',repo:dr.project&&(dr.project.name||dr.project.rootPath)};renderTabs();}
      if(x.type==='scm')lastScm=x.status||null;
      if(x.type==='accountSwitched'){pickAccount('\u2713 '+(x.message||''));return;}
      // Message riêng của app (không có ở extension): chat.js không biết, bridge nuốt.
      if(x.type==='sessionsChanged'){if(dOpen){clearTimeout(dDeb);dDeb=setTimeout(fillDrawer,800);}return;}
      if(x.type==='portsChanged'){pickPorts();return;}
      if(x.type==='quotaChanged'){if(quotaPane)quotaPane.draw(x.quota);return;}
      if(x.type==='portKilled'){portKilled(x);return;}
      if(x.type==='agentDone'){agentDone(x);return;}
      if(x.type==='vpnDone'){vpnDone(x);return;}
      if(x.type==='unlockDone'){pickMore((x.ok?'\u2713 ':'\u2717 ')+(x.detail||''));return;}
      if(x.type==='commandDone'){commandDone(x);return;}
      if(x.type==='totpChanged'){pickTotp();return;}
      if(x.type==='cliUpdates'){cliDrifts=x.drifts||[];markMore();if(docked)renderTree();return;}
      if(x.type==='cliUpdated'){pickMore((x.ok?'\u2713 ':'\u2717 ')+x.provider+(x.ok?' updated':' update failed')+(x.output?' \u2014 '+x.output.split('\n').slice(-2).join(' '):''));return;}
      if(x.type==='workspaceAdded'||x.type==='projectAdded'){var cb=afterAdd;afterAdd=null;if(cb)cb(x);return;}
      inbound(x);
    };
    sse.onerror=function(){
      clientId=null;
      // EventSource tự nối lại, nhưng chỉ khi ống chưa đóng hẳn; đóng hẳn thì tự lo.
      if(sse&&sse.readyState===2){retry=Math.min(retry+1,6);setTimeout(connect,Math.pow(2,retry)*250);}
    };
  }

  // ---------- sheet chọn ----------
  var sheet=null;
  function closeSheet(){var s=document.getElementById('sheet');if(!s)return;s.hidden=true;s.textContent='';sheet=null;}
  /** Dưới ngưỡng này thì ô lọc chỉ chiếm chỗ; trên nó thì cuộn tay qua 40 repo mới là cái tốn. */
  var FILTER_MIN=8;
  /** `stacked`: dòng hai tầng, dành cho danh sách mà chú thích dài (session), chứ không cho
   *  project — ở đó chú thích chỉ là tên workspace và một tầng vừa gấp đôi số dòng thấy được. */
  /** `note`: một dòng chữ trên danh sách — chat.js không có toast, đây là chỗ báo kết quả vừa bấm. */
  function openSheet(title,items,onPick,stacked,note){
    var s=document.getElementById('sheet'); if(!s)return;
    s.textContent=''; s.hidden=false; sheet=s;
    var box=document.createElement('div'); box.className='sheet-box';
    var head=document.createElement('div'); head.className='sheet-head';
    head.appendChild(document.createTextNode(title));
    var x=document.createElement('button'); x.className='sheet-x'; x.textContent='✕';
    x.onclick=closeSheet; head.appendChild(x); box.appendChild(head);
    var list=document.createElement('div'); list.className='sheet-list';
    if(note){var n=document.createElement('div');n.className='sheet-empty';n.textContent=note;list.appendChild(n);}
    if(!items.length){var e=document.createElement('div');e.className='sheet-empty';e.textContent='Nothing here yet.';list.appendChild(e);}
    var rows=[];
    for(var i=0;i<items.length;i++)(function(it){
      var row=document.createElement('button'); row.className=stacked?'sheet-row stacked':'sheet-row';
      var main=document.createElement('span'); main.className='sheet-label'; main.textContent=it.label;
      row.appendChild(main);
      if(it.description){var d=document.createElement('span');d.className='sheet-desc';d.textContent=it.description;row.appendChild(d);}
      row.onclick=function(){closeSheet();onPick(it);};
      // Lọc cả description: repo hay được nhớ theo workspace ("gogox") chứ không theo tên đầy đủ.
      rows.push({el:row,hay:(it.label+' '+(it.description||'')+' '+(it.hay||'')).toLowerCase()});
      list.appendChild(row);
    })(items[i]);
    if(items.length>=FILTER_MIN)box.appendChild(filterBar(rows,list));
    box.appendChild(list); s.appendChild(box);
    s.onclick=function(ev){if(ev.target===s)closeSheet();};
  }
  /**
   * Ô lọc của sheet. Mỗi từ khoá phải khớp ĐỘC LẬP (gõ "chat admin" ra order-chatbot-admin),
   * vì tên repo dài thì thứ người ta nhớ là hai mảnh rời chứ không phải một chuỗi liền.
   * WebKit 279904: trong PWA cài ra home screen, tap input KHÔNG bật bàn phím — nên đây là
   * tiện ích cho tab Safari, không phải đường duy nhất tới một dòng (cuộn vẫn còn).
   */
  function filterBar(rows,list){
    var wrap=document.createElement('div'); wrap.className='sheet-filter';
    var input=document.createElement('input'); input.type='text'; input.className='sheet-input';
    input.placeholder='Filter…'; input.setAttribute('autocapitalize','none');
    input.setAttribute('autocorrect','off'); input.setAttribute('spellcheck','false');
    var none=document.createElement('div'); none.className='sheet-empty'; none.textContent='No match.'; none.hidden=true;
    input.oninput=function(){
      var terms=input.value.toLowerCase().split(/\s+/).filter(Boolean), shown=0;
      for(var i=0;i<rows.length;i++){
        var ok=true;
        for(var t=0;t<terms.length;t++)if(rows[i].hay.indexOf(terms[t])<0){ok=false;break;}
        rows[i].el.hidden=!ok; if(ok)shown++;
      }
      none.hidden=shown>0; list.scrollTop=0;
    };
    var clear=document.createElement('button'); clear.className='sheet-clear'; clear.type='button'; clear.textContent='✕';
    clear.onclick=function(){input.value='';input.oninput();};
    wrap.appendChild(input); wrap.appendChild(clear); wrap.appendChild(none);
    return wrap;
  }
  function choices(kind){
    return fetch('/api/choices?kind='+encodeURIComponent(kind)+'&c='+encodeURIComponent(clientId||''))
      .then(function(r){return r.json();}).then(function(x){return x.items||[];}).catch(function(){return [];});
  }

  function pickOption(kind){
    choices(kind).then(function(items){
      var rows=[{label:'Default',value:''}].concat(items,[{label:'Custom…',value:'__custom__'}]);
      openSheet(kind,rows,function(it){
        var v=it.value;
        if(v==='__custom__'){v=window.prompt(kind+' value')||'';v=v.trim();if(!v)return;}
        POST({type:'setOption',kind:kind,value:v||undefined});
      });
    });
  }
  function pickProvider(){
    choices('provider').then(function(items){
      openSheet('Provider',items,function(it){POST({type:'setProvider',provider:it.value});});
    });
  }
  function pickSlash(){
    choices('slash').then(function(items){
      if(!items.length){inbound({type:'error',message:'Slash commands are read from the CLI on its first turn — send one message, then try again.'});return;}
      openSheet('Slash command',items,function(it){inbound({type:'insertText',text:it.value});});
    });
  }
  function state(limit){return fetch('/api/sessions'+(limit?'?limit='+limit:'')).then(function(r){return r.json();});}
  function pickProject(){
    state().then(function(s){
      var byWs={}; for(var i=0;i<s.workspaces.length;i++)byWs[s.workspaces[i].id]=s.workspaces[i].name;
      var items=s.projects.map(function(p){return {label:p.name,description:byWs[p.workspaceId]||p.rootPath,value:p.id};});
      // `account` chỉ có khi host đặt altAccountFile; không có thì không hiện lối vào.
      var hasAcct=s.projects.some(function(p){return !!p.account;});
      if(hasAcct)items.unshift({label:'\u21C4 Claude account\u2026',value:'__account__'});
      openSheet('Project',items,function(it){
        if(it.value==='__account__'){pickAccount();return;}
        POST({type:'openProject',projectId:it.value});
      });
    });
  }
  /** Bản mobile của `Switch Claude Account`: chạm một project là đảo acc của nó, như lệnh desktop. */
  function pickAccount(note){
    state().then(function(s){
      var byWs={}; for(var i=0;i<s.workspaces.length;i++)byWs[s.workspaces[i].id]=s.workspaces[i].name;
      var items=s.projects.filter(function(p){return !!p.account;}).map(function(p){
        return {label:p.name,description:p.account+' \u00B7 '+(byWs[p.workspaceId]||p.rootPath),value:p.id};});
      openSheet('Claude account',items,function(it){POST({type:'switchAccount',projectId:it.value});},false,note);
    });
  }
  function ago(ms){var d=Date.now()-ms;var m=Math.round(d/60000);
    if(m<1)return 'just now'; if(m<60)return m+'m ago';
    var h=Math.round(m/60); if(h<24)return h+'h ago'; return Math.round(h/24)+'d ago';}
  /** Bản ngắn cho cột trái: `now`, `2m`, `3h`, `4d`. */
  function agoTag(ms){var a=ago(ms);return a==='just now'?'now':a.replace(' ago','');}
  function openPicked(it){
    var i=it.value.indexOf('|');
    POST({type:'openSession',provider:it.value.slice(0,i),id:it.value.slice(i+1)});
  }
  /** Project lạ có tên là cả đường dẫn (/Users/…/devhub-vscode) ⇒ lấy đoạn cuối trước khi cắt. */
  function shortName(n){n=String(n||'').replace(/\/+$/,'');n=n.slice(n.lastIndexOf('/')+1);return n.length>15?n.slice(0,14)+'\u2026':n;}
  /** Tên tay đặt > tên model đặt (label.rs) > câu gõ đầu tiên. */
  function sName(x){return x.name||(x.note&&x.note.name)||x.title;}
  function sLine(x){return (x.note&&x.note.line)||'';}
  /** Đang chờ thẻ quyền/câu hỏi thì lượt vẫn `running` nhưng đúng là đang đợi người. */
  function sNeed(x){return !!x.asking||(x.status!=='running'&&!!(x.note&&x.note.need));}
  /** Phần còn lại, chat đang chạy đứng đầu (server đã xếp theo giờ; sort của WebKit cũ không ổn định ⇒ ghép tay). */
  function sRest(list){var run=[],rest=[];list.forEach(function(x){if(!sNeed(x))(x.status==='running'?run:rest).push(x);});return run.concat(rest);}
  /** Cất ngay trên màn, không đợi server: vòng POST → sessionsChanged → tải lại mất ~1 s. */
  function clearNeed(x){if(x.note)x.note.need=false;if(docked)renderTree();POST({type:'clearNeed',provider:x.provider,id:x.nativeSessionId});}
  function sessionItems(list){
    return list.map(function(x){
      // Thời gian đứng ĐẦU, tên project cắt còn 15 ký tự: dòng mô tả trên điện thoại chỉ chứa ~40 ký tự.
      // Tên đầy đủ vẫn nằm trong `hay` để ô lọc tìm được.
      return {label:sName(x),description:sNeed(x)?agoTag(x.updatedAt)+' · '+(x.asking?'waiting for your answer':sLine(x)):agoTag(x.updatedAt)+' · '+(x.status!=='running'&&sLine(x)||x.status),hay:x.projectName+' '+sLine(x),
              value:x.provider+'|'+x.nativeSessionId};
    });
  }
  // ---------- drawer lịch sử ----------
  /**
   * Lịch sử là ngăn kéo mép trái chứ không phải bottom sheet như mấy picker khác: đây là thứ
   * bấm nhiều nhất trên điện thoại, và vuốt tới được bằng ngón đang giữ máy — nút 🕓 thì nằm
   * tận đỉnh header. Dòng dùng lại đúng class `sheet-*` để không sinh bảng màu thứ hai.
   */
  var drawer=null,dScrim=null,dBox=null,dOpen=false,dHide=null;
  function dcls(open,drag){if(drawer)drawer.className=(open?'open':'')+(drag?' dragging':'');}
  function buildDrawer(){
    drawer=document.createElement('div'); drawer.id='drawer'; drawer.hidden=true;
    dScrim=document.createElement('div'); dScrim.className='scrim'; drawer.appendChild(dScrim);
    dBox=document.createElement('div'); dBox.className='drawer-box'; drawer.appendChild(dBox);
    drawer.onclick=function(ev){if(ev.target===dScrim)settle(false);};
    var touch=function(){dTouch=Date.now();};
    dBox.addEventListener('touchstart',touch,true); dBox.addEventListener('pointerdown',touch,true);
    document.body.appendChild(drawer);
  }
  function showDrawer(){if(!drawer)buildDrawer();if(dHide){clearTimeout(dHide);dHide=null;}drawer.hidden=false;}
  /** Chỉ chốt trạng thái; không fetch lại — kéo tay gọi hàm này ở lúc nhả ngón. */
  function settle(open){
    if(!drawer)return;
    // Đang ghim thành cột trái thì không có chuyện "đóng" theo thao tác chọn/Esc — chỉ ☰/⌘B mới tắt.
    if(docked&&!open)return;
    dcls(open,false); dBox.style.transform=''; drawer.style.removeProperty('--d-op'); dOpen=open;
    // Ẩn hẳn sau khi trượt xong: scrim trong suốt vẫn ăn tap nếu để nguyên trong DOM.
    if(!open)dHide=setTimeout(function(){dHide=null;if(!dOpen)drawer.hidden=true;},220);
  }
  function headBtn(text,title,fn){var b=document.createElement('button');b.className='sheet-x';b.textContent=text;b.title=title;b.onclick=fn;return b;}
  function drawerHead(){
    var head=document.createElement('div'); head.className='sheet-head';
    head.appendChild(document.createTextNode('History'));
    var tools=document.createElement('span'); tools.className='sheet-tools';
    tools.appendChild(headBtn('\u27F3','Refresh history',function(){POST({type:'refreshHistory'});}));
    // Điện thoại: drawer chỉ rộng 82% ⇒ 8 nút tràn ra ngoài, đè lên chat. Chỉ giữ ⟳ ⚙ +, phần còn lại nằm trong ⚙.
    if(isDesk()){
      tools.appendChild(headBtn('\uD83D\uDCC1','Projects',function(){settle(false);manageProjects();}));
      tools.appendChild(headBtn('\uD83D\uDD0C','Ports',function(){settle(false);pickPorts();}));
      tools.appendChild(headBtn('\uD83D\uDCCA','Quota',function(){settle(false);openQuota();}));
      tools.appendChild(headBtn('\uD83E\uDD16','Agents',function(){settle(false);pickAgents();}));
      tools.appendChild(headBtn('>_','Terminal (\u2303`)',function(){settle(false);termToggle();}));
      if(sqlOn())tools.appendChild(headBtn('\uD83D\uDDC4','SQL',function(){settle(false);openSql();}));
    }
    var more=headBtn('\u2699','VPN, 2FA, updates',function(){settle(false);pickMore();});more.id='more-btn';tools.appendChild(more);markMore();
    tools.appendChild(headBtn('+','New chat',function(){settle(false);POST({type:'newTab'});}));
    head.appendChild(tools); return head;
  }
  /**
   * Trang đầu nhỏ (DPAGE) cho nhanh qua Tailscale, cuộn gần đáy thì tự thêm một trang. `slim=1`: bỏ
   * usage khỏi mỗi dòng (~70% payload). Bản lần trước nằm trong localStorage ⇒ mở app là drawer có
   * ngay; bản mới về chỉ dựng lại DOM khi nó khác bản đang hiện.
   */
  var DPAGE=60,DFIND=500,DCACHE='devhub.mobile.history',dLimit=DPAGE,dText='',dBusy=false,dDeb=null,dSeq=0,dTouch=0,dPend=null,DHOLD=1200;
  try{dText=localStorage.getItem(DCACHE)||'';}catch(e){}
  function moreRows(){if(dBusy)return;dLimit+=100;fillDrawer();}
  /**
   * MỌI session, không lọc theo project: trên điện thoại ngăn kéo này là cách duy nhất nhảy
   * ngang giữa các repo (không có cây bên trái), mà lọc theo project thì đúng cái đó bị chặn.
   * Danh sách đã sắp theo lần sửa gần nhất ở host, và mỗi dòng tự mang tên project.
   */
  function fillDrawer(){
    if(!drawer)buildDrawer();
    if(docked)return fillTree();
    if(dText&&!dBox.firstChild){try{drawList(JSON.parse(dText));}catch(e){dText='';}}
    // Trang thêm, sessionsChanged và nút 🕓 có thể chồng nhau: chỉ response của lần gọi mới nhất được vẽ.
    var seq=++dSeq;dBusy=true;
    return fetch('/api/sessions?slim=1&limit='+dLimit).then(function(r){if(!r.ok)throw r;return r.text();}).then(function(t){
      if(seq!==dSeq)return;dBusy=false;if(t===dText&&dBox.firstChild)return;dText=t;
      try{localStorage.setItem(DCACHE,t);}catch(e){}
      drawSoon(t);
    }).catch(function(){if(seq===dSeq)dBusy=false;});
  }
  /** Mở drawer là vẽ bản cache, rồi bản mới về (đang chạy thì kèm sessionsChanged mỗi ~1 s) dựng lại cả list: mục
   *  "Running" chen lên đầu đẩy mọi dòng xuống, iOS bắn click vào dòng MỚI nằm dưới ngón tay ⇒ bấm chat nào cũng
   *  thành chat đang chạy. Ngón vừa chạm (chạm/cuộn) thì hoãn vẽ tới lúc rảnh tay. */
  function drawSoon(t){
    if(dPend){clearTimeout(dPend);dPend=null;}
    var wait=dTouch+DHOLD-Date.now();
    if(wait>0){dPend=setTimeout(function(){dPend=null;if(dText===t)drawSoon(t);},wait);return;}
    try{drawList(JSON.parse(t));}catch(e){}
  }
  function drawList(s){
    // Chat đang đợi người trả lời lên đầu, rồi tới đang chạy: chỗ duy nhất bấm Stop được từ xa.
    var need=s.sessions.filter(sNeed),all=need.concat(sRest(s.sessions)),items=sessionItems(all),rows=[];
    var list=document.createElement('div'); list.className='sheet-list';
    if(!items.length){var e=document.createElement('div');e.className='sheet-empty';e.textContent='Nothing here yet.';list.appendChild(e);}
    for(var i=0;i<items.length;i++)(function(it,x){
      if(i===0&&need.length)list.appendChild(sectionHead('Needs you'));
      if(i===need.length&&i)list.appendChild(sectionHead('Recent'));
      var line=document.createElement('div'); line.className='sheet-line'+(i<need.length?' need':''); line.setAttribute('data-k',it.value);
      var row=document.createElement('button'); row.className='sheet-row stacked'+(it.value===curSid?' on':'');
      var main=document.createElement('span'); main.className='sheet-label'; main.textContent=(x.status==='running'?'\u25CF ':'')+it.label;
      // Icon + nhãn repo ngắn như cột trái trên máy.
      var top=document.createElement('span'),ic=document.createElement('span'),rn=tabRepo(x.projectName); top.className='sheet-top'; ic.className='tree-ic'; ic.appendChild(provIcon(x.provider)); top.appendChild(ic);
      if(rn){var rp=document.createElement('span'); rp.className='tab-repo'; rp.textContent=rn; top.appendChild(rp);}
      top.appendChild(main); row.appendChild(top);
      var d=document.createElement('span'); d.className='sheet-desc'; d.textContent=it.description; row.appendChild(d);
      row.onclick=function(){settle(false);openPicked(it);};
      // Chuột phải trên desktop; trên điện thoại thì nút ⋯.
      row.oncontextmenu=function(ev){ev.preventDefault();sessionActions(x);};
      var more=document.createElement('button'); more.className='sheet-more'; more.textContent='\u22EF'; more.title='Actions';
      more.onclick=function(){sessionActions(x);};
      line.appendChild(row);
      if(i<need.length&&!x.asking){var dn=document.createElement('button'); dn.className='sheet-more sheet-done'; dn.textContent='\u2713'; dn.title='Done \u2014 take it off this list'; dn.onclick=function(){line.hidden=true;clearNeed(x);}; line.appendChild(dn);}
      // Dòng đang chờ đã có ✓: bỏ ⋯ cho tên và câu hỏi thêm chỗ (menu vẫn mở được khi chat về Recent).
      else line.appendChild(more);
      rows.push({el:line,hay:(it.label+' '+(it.description||'')+' '+(it.hay||'')).toLowerCase()});
      list.appendChild(line);
    })(items[i],all[i]);
    if(s.total>dLimit){var m=document.createElement('button');m.className='sheet-row';m.textContent='Show more ('+(s.total-dLimit)+' older)\u2026';
      m.onclick=moreRows;list.appendChild(m);
      list.onscroll=function(){if(list.scrollTop+list.clientHeight>list.scrollHeight-400)moreRows();};}
    // Cột ghim được dựng lại mỗi lần status đổi: giữ chữ đang lọc, chỗ đang cuộn và focus.
    var oIn=dBox.querySelector('.sheet-input'),q=oIn?oIn.value:'',focus=oIn&&document.activeElement===oIn,oList=dBox.querySelector('.sheet-list'),top=oList?oList.scrollTop:0;
    dBox.textContent='';
    dBox.appendChild(drawerHead());
    if(items.length>=FILTER_MIN)dBox.appendChild(filterBar(rows,list));
    dBox.appendChild(list);
    var nIn=dBox.querySelector('.sheet-input');
    // Ô lọc chỉ lọc những dòng đã tải: gõ vào là nới hẳn lên DFIND để tìm được chat cũ.
    if(nIn){var filt=nIn.oninput;nIn.oninput=function(){filt();if(nIn.value&&dLimit<DFIND&&s.total>dLimit){dLimit=DFIND;fillDrawer();}};}
    if(nIn&&q){nIn.value=q;nIn.oninput();}
    if(nIn&&focus)nIn.focus();
    list.scrollTop=top;
  }
  function pickHistory(){
    if(docked){var i=dBox&&dBox.querySelector('.sheet-input');if(i)i.focus();return;}
    showDrawer();fillDrawer();markCurrent(true);settle(true);
  }
  // ---------- cột trái (desktop) ----------
  /**
   * Chuột + cửa sổ rộng ⇒ drawer thành cột trái cố định như cây của extension; ☰ hoặc ⌘B bật/tắt,
   * nhớ qua localStorage. Màn cảm ứng giữ drawer vuốt: ở đó chiều ngang là thứ hiếm nhất.
   */
  var DESK=window.matchMedia?window.matchMedia('(pointer: fine)'):{matches:false},DOCK_MIN=900,docked=false;
  function isDesk(){return DESK.matches;}
  function wantDock(){try{return localStorage.getItem('devhub.dock')!=='0';}catch(e){return true;}}
  function applyDock(){
    var d=isDesk()&&window.innerWidth>=DOCK_MIN&&wantDock();
    if(d===docked)return;
    document.body.classList.toggle('docked',d);
    if(d){docked=true;showDrawer();dcls(true,false);dOpen=true;fillDrawer();}
    else{docked=false;settle(false);}
  }
  /** Kéo mép phải cột trái để đổi bề rộng (nhớ qua localStorage); bấm đúp = về 300px. Chừa ≥420px cho chat. */
  (function(){
    var root=document.documentElement,K='devhub.dockW';
    function setW(w,save){w=Math.round(Math.max(200,Math.min(w,640,window.innerWidth-420)));root.style.setProperty('--dock-w',w+'px');
      if(save)try{localStorage.setItem(K,String(w));}catch(e){}}
    function restore(){try{var w0=+localStorage.getItem(K);if(w0)setW(w0,false);}catch(e){}}
    // Thu nhỏ cửa sổ thì co cột theo trần mới (vẫn nhớ bề rộng đã chọn cho lúc cửa sổ rộng lại).
    restore(); window.addEventListener('resize',restore);
    var g=document.createElement('div');g.id='dock-grip';g.title='Drag to resize \u00B7 double-click to reset';document.body.appendChild(g);
    g.ondblclick=function(){root.style.removeProperty('--dock-w');try{localStorage.removeItem(K);}catch(e){}};
    g.onmousedown=function(e){
      if(e.button!==0)return; e.preventDefault(); g.classList.add('on'); document.body.classList.add('dock-resizing');
      function mv(ev){setW(ev.clientX,false);}
      function up(ev){document.removeEventListener('mousemove',mv,true);document.removeEventListener('mouseup',up,true);
        g.classList.remove('on');document.body.classList.remove('dock-resizing');setW(ev.clientX,true);}
      document.addEventListener('mousemove',mv,true);document.addEventListener('mouseup',up,true);
    };
  })();
  function toggleDock(){
    if(!(isDesk()&&window.innerWidth>=DOCK_MIN)){if(dOpen)settle(false);else pickHistory();return;}
    try{localStorage.setItem('devhub.dock',wantDock()?'0':'1');}catch(e){}
    applyDock();
  }
  /** Cả drawer vuốt trên điện thoại: danh sách không đổi thì fillDrawer KHÔNG vẽ lại, nên vệt `on` cũ (thường là chat
   *  đang chạy vừa xem) cứ nằm đó dù đã đổi chat. `jump` = vừa mở drawer ⇒ cuộn dòng đang xem vào tầm mắt. */
  function markCurrent(jump){
    if(!dBox)return;
    var ls=dBox.querySelectorAll('[data-k]'),cur=null;
    for(var i=0;i<ls.length;i++){var on=ls[i].getAttribute('data-k')===curSid,t=ls[i].className==='sheet-line'?ls[i].firstChild:ls[i];
      t.classList.toggle('on',on);if(on)cur=t;}
    // Tự tính thay vì scrollIntoView: trên iOS nó cuộn luôn cả trang phía sau drawer.
    var l=jump&&cur&&dBox.querySelector('.sheet-list');if(!l)return;
    var lr=l.getBoundingClientRect(),r=cur.getBoundingClientRect();
    if(r.top<lr.top||r.bottom>lr.bottom)l.scrollTop+=r.top-lr.top-lr.height/3;
  }
  // Icon provider vẽ bằng SVG, đúng 16px như icon cây VS Code: ký tự ✳/◎ chỉ chiếm ~60% ô chữ nên trông bé.
  var SVGNS='http://www.w3.org/2000/svg';
  function provIcon(provider){
    var sv=document.createElementNS(SVGNS,'svg'); sv.setAttribute('viewBox','0 0 24 24'); sv.setAttribute('width','16'); sv.setAttribute('height','16'); sv.setAttribute('class','prov-ic');
    if(provider==='claude'){
      // Tia toả từ tâm, dài ngắn xen kẽ như logo Claude.
      for(var i=0;i<12;i++){var a=i*Math.PI/6,r=i%2?8.5:11,l=document.createElementNS(SVGNS,'line');
        l.setAttribute('x1',12+Math.cos(a)*2.2);l.setAttribute('y1',12+Math.sin(a)*2.2);l.setAttribute('x2',12+Math.cos(a)*r);l.setAttribute('y2',12+Math.sin(a)*r);
        l.setAttribute('stroke','#d97757');l.setAttribute('stroke-width','2.4');l.setAttribute('stroke-linecap','round');sv.appendChild(l);}
    }else{
      // Codex: ba vòng elip xoắn quanh tâm, nét theo màu chữ.
      for(var j=0;j<3;j++){var e=document.createElementNS(SVGNS,'ellipse');e.setAttribute('cx','12');e.setAttribute('cy','12');e.setAttribute('rx','10');e.setAttribute('ry','4.6');
        e.setAttribute('transform','rotate('+(j*60)+' 12 12)');e.setAttribute('fill','none');e.setAttribute('stroke','currentColor');e.setAttribute('stroke-width','1.8');sv.appendChild(e);}
    }
    return sv;
  }
  // ---------- thanh tab (desktop) ----------
  /**
   * Tab của các chat đã mở, như tab editor của extension. Chỉ là danh sách phía trang (localStorage):
   * host vẫn một client một session, bấm tab = openSession. Đóng tab không dừng chat đang chạy.
   */
  var TABS_MAX=12,tabs=(function(){try{return JSON.parse(localStorage.getItem('devhub.tabs')||'[]')||[];}catch(e){return [];}})(),tabBar=null;
  // Chat mới chưa gửi (draft, curSid=null): một tab tạm ở cuối, không lưu — gửi tin đầu thì tab thật của session thay chỗ.
  var tabDraft=null;
  function tabSave(){try{localStorage.setItem('devhub.tabs',JSON.stringify(tabs));}catch(e){}}
  function tabUpsert(se,add){
    var k=se.provider+'|'+se.nativeSessionId,t=null;
    for(var i=0;i<tabs.length;i++)if(tabs[i].k===k){t=tabs[i];break;}
    if(!t){if(!add)return;t={k:k};tabs.push(t);
      // Quá trần thì bỏ tab cũ nhất không phải tab đang xem.
      while(tabs.length>TABS_MAX){var j=0;while(j<tabs.length&&tabs[j].k===k)j++;tabs.splice(j,1);}}
    t.title=se.name||se.title||'chat'; t.provider=se.provider; t.status=se.status; if(se.projectName||se.cwd)t.repo=se.projectName||se.cwd;
    tabSave(); renderTabs();
  }
  function tabRekey(o,n){
    var i=-1,j=-1; for(var q=0;q<tabs.length;q++){if(tabs[q].k===o)i=q;if(tabs[q].k===n)j=q;} if(i<0)return;
    if(j>=0)tabs.splice(i,1); else tabs[i].k=n; tabSave();
  }
  function tabSync(list){
    var by={},ch=false; for(var i=0;i<list.length;i++)by[list[i].provider+'|'+list[i].nativeSessionId]=list[i];
    // `pending:` chỉ sống trong lượt đầu (đang chạy ⇒ luôn có trong list): vắng mặt = đã rekey/mồ côi, bỏ.
    for(var r=tabs.length-1;r>=0;r--)if(tabs[r].k.indexOf('|pending:')>0&&!by[tabs[r].k]&&tabs[r].k!==curSid){tabs.splice(r,1);ch=true;}
    tabs.forEach(function(t){var x=by[t.k];if(x&&(x.status!==t.status||sName(x)!==t.title||(x.projectName&&x.projectName!==t.repo))){t.status=x.status;t.title=sName(x);if(x.projectName)t.repo=x.projectName;ch=true;}});
    if(ch){tabSave();renderTabs();}
  }
  /** ⌘[ / ⌘]: tab trước / kế theo thứ tự trên thanh tab, hết thì vòng lại. `curSid` chỉ đổi khi server trả lời,
   *  nên bấm nhanh phải đếm từ tab vừa nhắm tới chứ không từ tab đang hiện. */
  var tabWant=null;
  function tabStep(dir){
    if(!tabs.length)return;
    var from=tabWant&&Date.now()-tabWant.at<1500?tabWant.k:curSid,i=-1; for(var j=0;j<tabs.length;j++)if(tabs[j].k===from)i=j;
    var n=tabs[i<0?(dir>0?0:tabs.length-1):(i+dir+tabs.length)%tabs.length]; tabWant={k:n.k,at:Date.now()};
    if(n.k!==from)openPicked({value:n.k});
  }
  function tabClose(k){
    var i=-1; for(var j=0;j<tabs.length;j++)if(tabs[j].k===k)i=j; if(i<0)return;
    tabs.splice(i,1); tabSave();
    if(k===curSid){var n=tabs[i]||tabs[i-1]; if(n)openPicked({value:n.k}); else POST({type:'newTab'});}
    renderTabs();
  }
  // Đóng loạt (menu chuột phải): giữ tab theo `keep(i)`; tab đang xem bị đóng thì nhảy sang tab còn lại gần nhất.
  function tabCloseMany(keep){
    var ci=-1,kept=[]; for(var i=0;i<tabs.length;i++){if(tabs[i].k===curSid)ci=i; if(keep(i))kept.push(tabs[i]);}
    if(kept.length===tabs.length)return;
    var curGone=ci>=0&&!keep(ci),n=null;
    if(curGone){for(var d=1;d<tabs.length&&!n;d++){if(ci+d<tabs.length&&keep(ci+d))n=tabs[ci+d]; else if(ci-d>=0&&keep(ci-d))n=tabs[ci-d];}}
    tabs=kept; tabSave();
    if(curGone){if(n)openPicked({value:n.k}); else POST({type:'newTab'});}
    renderTabs();
  }
  /**
   * Menu chuột phải native (NSMenu tại con trỏ) trong cửa sổ app; trả false ở trình duyệt/điện thoại để bên gọi
   * dùng sheet. Nhãn đi base64url (UTF-8) vì URL của window.open bị Chromium chuẩn hoá. Đóng menu không chọn
   * thì không có callback — menu sau ghi đè cái treo.
   */
  var menuCb=null;
  function nativeMenu(items,onPick){
    if(!isDesk()||!window.ipc||!/DevHubDesk/.test(navigator.userAgent))return false;
    menuCb={items:items,f:onPick};
    var j=JSON.stringify(items.map(function(x){return x.sep?null:x.label;}));
    window.ipc.postMessage('menu:'+btoa(unescape(encodeURIComponent(j))).replace(/\+/g,'-').replace(/\//g,'_').replace(/=+$/,''));
    return true;
  }
  window.devhubMenu=function(i){var c=menuCb;menuCb=null;if(c&&c.items[i]&&!c.items[i].sep)c.f(c.items[i]);};
  function tabMenu(t){
    var i=-1; for(var j=0;j<tabs.length;j++)if(tabs[j].k===t.k)i=j; if(i<0)return;
    var items=[{label:'Close',value:'c'},{sep:1}];
    if(tabs.length>1)items.push({label:'Close Others',value:'o'});
    if(i<tabs.length-1)items.push({label:'Close to the Right',value:'r'});
    if(i>0)items.push({label:'Close to the Left',value:'l'});
    items.push({label:'Close All',value:'a'});
    var pick=function(it){
      var v=it.value; if(v==='c')return tabClose(t.k);
      // Tìm lại vị trí lúc bấm: danh sách có thể đã đổi trong lúc sheet mở.
      var p=-1; for(var q=0;q<tabs.length;q++)if(tabs[q].k===t.k)p=q; if(p<0&&v!=='a')return;
      tabCloseMany(v==='o'?function(q){return q===p;}:v==='r'?function(q){return q<=p;}:v==='l'?function(q){return q>=p;}:function(){return false;});
    };
    if(!nativeMenu(items,pick))openSheet(tabShort(t.title),items.filter(function(x){return !x.sep;}),pick);
  }
  /**
   * Kéo đổi thứ tự bằng mouse event, không dùng HTML5 DnD: chat.js bắt dragover/drop toàn trang để đính kèm file.
   * Kéo quá 4px mới tính là kéo, và nuốt cú click ngay sau đó để không mở tab vừa thả.
   */
  var tabDrag=null;
  function tabDragStart(ev,b){
    if(ev.button!==0||ev.target.closest('.tab-x'))return;
    tabDrag={b:b,x:ev.clientX,on:false};
    function mv(e){
      var d=tabDrag; if(!d)return;
      if(!d.on){if(Math.abs(e.clientX-d.x)<4)return; d.on=true; b.classList.add('drag'); tabBar.classList.add('dragging');}
      var sib=tabBar.children,ref=null;
      for(var i=0;i<sib.length;i++){var c=sib[i]; if(c===b)continue; var r=c.getBoundingClientRect(); if(e.clientX<r.left+r.width/2){ref=c;break;}}
      if(ref!==b.nextSibling&&!(ref===null&&b===tabBar.lastChild))tabBar.insertBefore(b,ref);
      var tr=tabBar.getBoundingClientRect(); if(e.clientX<tr.left+20)tabBar.scrollLeft-=12; else if(e.clientX>tr.right-20)tabBar.scrollLeft+=12;
    }
    function up(){
      document.removeEventListener('mousemove',mv,true); document.removeEventListener('mouseup',up,true);
      var d=tabDrag; tabDrag=null; if(!d||!d.on)return;
      b.classList.remove('drag'); tabBar.classList.remove('dragging');
      var by={},order=[]; tabs.forEach(function(t){by[t.k]=t;});
      for(var i=0;i<tabBar.children.length;i++){var t=by[tabBar.children[i].getAttribute('data-k')]; if(t)order.push(t);}
      if(order.length===tabs.length){tabs=order; tabSave();}
      var sw=function(e){e.stopPropagation();e.preventDefault();}; document.addEventListener('click',sw,true); setTimeout(function(){document.removeEventListener('click',sw,true);},0);
      renderTabs();
    }
    document.addEventListener('mousemove',mv,true); document.addEventListener('mouseup',up,true);
  }
  // Tên repo ngắn cho tab: ≤10 ký tự giữ nguyên; dài và ≥3 khúc ⇒ chữ đầu (entro-auto-workflow → EAW); còn lại lấy khúc đầu.
  function tabRepo(r){
    if(!r)return ''; r=String(r).replace(/\/+$/,''); r=r.slice(r.lastIndexOf('/')+1).replace(/\.(com|io|org|net|app|dev)$/i,'');
    if(r.length<=10)return r;
    var w=r.replace(/([a-z])([A-Z])/g,'$1 $2').split(/[-_. ]+/).filter(Boolean);
    return w.length>=3?w.map(function(x){return x[0];}).join('').toUpperCase():w[0].slice(0,10);
  }
  function tabShort(s){var w=String(s||'').trim().split(/\s+/);return w.length>5?w.slice(0,5).join(' '):w.join(' ');}
  function renderTabs(){
    if(!isDesk()||tabDrag&&tabDrag.on)return;
    if(!tabBar){tabBar=document.createElement('div');tabBar.id='tabs';var h=document.querySelector('header');if(!h)return;h.parentNode.insertBefore(tabBar,h);}
    tabBar.textContent='';
    tabs.forEach(function(t){
      var b=document.createElement('div'); b.className='tab'+(t.k===curSid?' on':''); b.title=(t.repo?tabRepo(t.repo)+' \u00B7 ':'')+t.title+(t.status?' \u00B7 '+t.status:'');
      var ic=document.createElement('span'); ic.className='tab-ic'; if(t.status==='running')ic.textContent='\u23F3'; else ic.appendChild(provIcon(t.provider)); b.appendChild(ic);
      var rp=tabRepo(t.repo); if(rp){var r=document.createElement('span'); r.className='tab-repo'; r.textContent=rp; b.appendChild(r);}
      var l=document.createElement('span'); l.className='tab-label'; l.textContent=tabShort(t.title); b.appendChild(l);
      var x=document.createElement('button'); x.className='tab-x'; x.textContent='\u00D7'; x.title='Close tab (the chat keeps running)';
      x.onclick=function(ev){ev.stopPropagation();tabClose(t.k);}; b.appendChild(x);
      b.onclick=function(){if(t.k!==curSid)openPicked({value:t.k});};
      b.onauxclick=function(ev){if(ev.button===1){ev.preventDefault();tabClose(t.k);}};
      b.oncontextmenu=function(ev){ev.preventDefault();tabMenu(t);};
      b.onmousedown=function(ev){tabDragStart(ev,b);}; b.setAttribute('data-k',t.k);
      tabBar.appendChild(b);
    });
    if(curSid===null&&tabDraft){
      var d=document.createElement('div'); d.className='tab on draft'; d.title='New chat \u00B7 not sent yet';
      var di=document.createElement('span'); di.className='tab-ic'; di.appendChild(provIcon(tabDraft.provider)); d.appendChild(di);
      var dp=tabRepo(tabDraft.repo); if(dp){var drp=document.createElement('span'); drp.className='tab-repo'; drp.textContent=dp; d.appendChild(drp);}
      var dl=document.createElement('span'); dl.className='tab-label'; dl.textContent='New chat'; d.appendChild(dl);
      // Đóng nháp = quay về tab cuối; không còn tab nào thì nháp là màn duy nhất, không có × .
      if(tabs.length){var dx=document.createElement('button'); dx.className='tab-x'; dx.textContent='\u00D7'; dx.title='Discard new chat';
        dx.onclick=function(ev){ev.stopPropagation();openPicked({value:tabs[tabs.length-1].k});}; d.appendChild(dx);}
      d.oncontextmenu=function(ev){ev.preventDefault();};
      tabBar.appendChild(d);
    }
    var on=tabBar.querySelector('.tab.on'); if(on&&on.scrollIntoView)try{on.scrollIntoView({block:'nearest',inline:'nearest'});}catch(e){}
  }
  // ---------- cây (cột trái desktop) ----------
  /**
   * Xếp theo việc chứ không theo thư mục: Needs you → Recent (đang chạy đứng đầu), rồi Ports. Chọn project ở header,
   * tìm chat cũ ở ô lọc. Trạng thái mở/đóng nhớ qua localStorage. Ports chỉ quét lúc mở nhánh hoặc ⟳,
   * vì cây dựng lại mỗi lần một session đổi status.
   */
  var tOpen=(function(){try{return JSON.parse(localStorage.getItem('devhub.tree')||'null')||{};}catch(e){return {};}})();
  var tData=null,REC=8,tRec=REC,tQuery='',tPorts=null,tSeq=0;
  function tIs(k){return !!tOpen[k];}
  function tToggle(k){tOpen[k]=!tOpen[k];try{localStorage.setItem('devhub.tree',JSON.stringify(tOpen));}catch(e){}
    if(tOpen[k]&&k==='ports')loadPorts(); else renderTree();}
  function loadPorts(){fetch('/api/ports').then(function(r){return r.json();}).then(function(d){tPorts=d.groups||[];renderTree();}).catch(function(){tPorts=[];renderTree();});}
  function fillTree(){
    // Đang lọc thì tải rộng: chat cũ không còn thư mục nào để lần tới, ô lọc là đường duy nhất.
    var seq=++tSeq;
    return fetch('/api/sessions?slim=1&perProject=15&limit='+(tQuery?DFIND:tRec)).then(function(r){return r.json();}).then(function(d){if(seq!==tSeq)return;tData=d;renderTree();
      // Nhánh mở sẵn từ lần trước (localStorage) mà chưa có dữ liệu thì quét luôn, không thì trống.
      if(tIs('ports')&&!tPorts)loadPorts();}).catch(function(){});
  }
  function tRow(depth,opts){
    var r=document.createElement('div'); r.className='tree-row'+(opts.cls?' '+opts.cls:''); r.style.paddingLeft=(6+depth*20)+'px';
    // Dòng lá (chat, cổng, bot) không giữ chỗ mũi tên: icon đứng đúng chỗ mũi tên của cấp con, như cây VS Code.
    if(!opts.leaf){var tw=document.createElement('span'); tw.className='tree-tw'; tw.textContent=opts.twisty===undefined?'':(opts.twisty?'\u25BE':'\u25B8'); r.appendChild(tw);}
    // Có dòng phụ thì icon + nhãn repo nằm chung hàng với tên, để dòng phụ sát lề và được trọn bề ngang.
    var top=r; if(opts.sub){top=document.createElement('span'); top.className='tree-top';}
    if(opts.iconEl){var ie=document.createElement('span'); ie.className='tree-ic'; ie.appendChild(opts.iconEl); top.appendChild(ie);}
    if(opts.icon){var ic=document.createElement('span'); ic.className='tree-ic'; ic.textContent=opts.icon; if(opts.color)ic.style.color=opts.color; r.appendChild(ic);}
    if(opts.repo){var rp=document.createElement('span'); rp.className='tab-repo'; rp.textContent=opts.repo; top.appendChild(rp);}
    var l=document.createElement('span'); l.className='tree-label'; l.textContent=opts.label;
    if(opts.sub){var two=document.createElement('span'),sb=document.createElement('span'); two.className='tree-two'; sb.className='tree-sub'; sb.textContent=opts.sub; top.appendChild(l); two.appendChild(top); two.appendChild(sb); r.appendChild(two); r.className+=' two';}
    else r.appendChild(l);
    if(opts.at){var tm=document.createElement('span'); tm.className='tree-time'; tm.setAttribute('data-at',opts.at); tm.textContent=agoTag(opts.at); top.appendChild(tm);}
    if(opts.badge){var b=document.createElement('span'); b.className='tree-badge'; b.textContent=opts.badge; r.appendChild(b);}
    if(opts.title)r.title=opts.title;
    if(opts.onClick)r.onclick=opts.onClick;
    if(opts.onMenu){r.oncontextmenu=function(ev){ev.preventDefault();opts.onMenu();};
      var m=document.createElement('button'); m.className='tree-more'; m.textContent='\u22EF'; m.title='Actions';
      // Có giờ thì ⋯ hiện thế chỗ giờ, không chen vào cuối dòng: chen là đẩy ✓/■ khỏi con trỏ, bấm ✓ trúng ⋯.
      m.onclick=function(ev){ev.stopPropagation();opts.onMenu();}; (opts.at?top:r).appendChild(m);}
    return r;
  }
  // Chỉ thay chữ giờ, không dựng lại cây: dựng lại là mất hover/menu đang mở.
  setInterval(function(){if(!dBox)return;var a=dBox.querySelectorAll('.tree-time');for(var i=0;i<a.length;i++)a[i].textContent=agoTag(+a[i].getAttribute('data-at'));},30000);
  function sessRow(x,depth){
    var k=x.provider+'|'+x.nativeSessionId,need=sNeed(x),line=x.asking?'waiting for your answer':x.status==='running'?'\u25CF Running\u2026':sLine(x),st=x.status==='failed'?'\u26A0 ':x.status==='cancelled'?'\u23F9 ':'';
    var r=tRow(depth,{leaf:true,cls:'tree-s'+(need?' need':'')+(x.status==='running'&&!need?' run':'')+(k===curSid?' on':''),iconEl:provIcon(x.provider),
      label:st+sName(x),sub:line,at:x.updatedAt,repo:tabRepo(x.projectName),title:sName(x)+'\n'+(line?line+'\n':'')+x.projectName+' \u00B7 '+x.provider+' \u00B7 '+x.status+' \u00B7 '+ago(x.updatedAt),
      onClick:function(){openPicked({value:k});},onMenu:function(){sessionActions(x);}});
    // Dừng một chạm ngay trên dòng: qua menu ⋯ là hai bước cho việc cần làm gấp nhất.
    if(x.status==='running'){var b=document.createElement('button');b.className='tree-stop';b.textContent='\u25A0';b.title='Stop';
      b.onclick=function(ev){ev.stopPropagation();POST({type:'stopSession',provider:x.provider,id:x.nativeSessionId});};r.appendChild(b);}
    if(need&&!x.asking){var dn=document.createElement('button');dn.className='tree-done';dn.textContent='\u2713';dn.title='Done \u2014 take it off this list';
      dn.onclick=function(ev){ev.stopPropagation();clearNeed(x);};r.appendChild(dn);}
    r.setAttribute('data-k',k); return r;
  }
  function renderTree(){
    if(!dBox||!tData)return;
    var d=tData,oList=dBox.querySelector('.sheet-list'),top=oList?oList.scrollTop:0,oIn=dBox.querySelector('.sheet-input'),focus=oIn&&document.activeElement===oIn;
    var list=document.createElement('div'); list.className='sheet-list tree';
    var ss=d.sessions||[];
    tabSync(d.sessions||[]);
    if(tQuery){
      // Lọc: danh sách phẳng trên những gì đã tải (fillTree nới lên DFIND khi có chữ).
      var terms=tQuery.toLowerCase().split(/\s+/).filter(Boolean),n=0;
      for(var j=0;j<ss.length;j++){var x=ss[j],hay=(sName(x)+' '+x.title+' '+sLine(x)+' '+x.projectName+' '+x.provider).toLowerCase(),ok=true;
        for(var t=0;t<terms.length;t++)if(hay.indexOf(terms[t])<0){ok=false;break;}
        if(ok){list.appendChild(sessRow(x,0));n++;}}
      if(!n){var e=document.createElement('div');e.className='sheet-empty';e.textContent='No match.';list.appendChild(e);}
    }else{
      var group=function(k,icon,color,label,rows){if(!rows.length)return;
        list.appendChild(tRow(0,{twisty:!tIs(k),icon:icon,color:color,label:label,badge:String(rows.length),cls:'tree-grp',onClick:function(){tToggle(k);}}));
        if(!tIs(k))rows.forEach(function(x){list.appendChild(sessRow(x,0));});};
      group('!need','\u25CF','#e8913a','Needs you',ss.filter(sNeed));
      group('!rec','\uD83D\uDD52','','Recent',sRest(ss).slice(0,tRec));
      if(!tIs('!rec')&&d.total>tRec)list.appendChild(tRow(0,{leaf:true,label:'Show more\u2026',cls:'tree-act',onClick:function(){tRec+=30;fillTree();}}));
      if(!tIs('!rec')&&tRec>REC)list.appendChild(tRow(0,{leaf:true,label:'Show less',cls:'tree-act',onClick:function(){tRec=REC;renderTree();}}));
      list.appendChild(tRow(0,{twisty:tIs('ports'),icon:'\uD83D\uDD0C',label:'Ports',badge:tPorts?String(tPorts.reduce(function(a,g){return a+g.procs.reduce(function(b,p){return b+p.ports.length;},0);},0)):'',onClick:function(){tToggle('ports');}}));
      // Nhóm theo repo như cây extension (host đã gom: Pinned → project → thư mục lạ → System).
      if(tIs('ports')&&tPorts)tPorts.forEach(function(g,gi){
        var gk='pg:'+g.name+(g.projectId||''),n=g.procs.reduce(function(b,p){return b+p.ports.length;},0);
        list.appendChild(tRow(1,{twisty:!tIs('!'+gk),icon:g.pinned?'\uD83D\uDCCC':'',label:g.name,badge:String(n),cls:g.known||g.pinned?'':'tree-act',onClick:function(){tToggle('!'+gk);}}));
        if(tIs('!'+gk))return;
        g.procs.forEach(function(p){p.ports.forEach(function(port){
          var it={port:port,proc:p,pinned:g.pinned};
          list.appendChild(tRow(2,{leaf:true,label:':'+port+'  '+p.command,badge:g.pinned?(p.group||''):'',title:(p.cwd||'')+' \u00B7 pid '+p.pid,onClick:function(){portActions(it);},onMenu:function(){portActions(it);}}));
        });});
      });
      list.appendChild(tRow(0,{icon:'>_',label:'Terminal',cls:'tree-act',title:'Toggle the terminal panel (\u2303`)',onClick:function(){termToggle();}}));
      if(sqlOn())list.appendChild(tRow(0,{icon:'\uD83D\uDDC4',label:'SQL\u2026',cls:'tree-act',onClick:function(){openSql();}}));
      list.appendChild(tRow(0,{icon:cliDrifts.length?'\u2699\u2191':'\u2699',label:'VPN, 2FA, updates\u2026',cls:'tree-act',onClick:function(){pickMore();}}));
      list.appendChild(tRow(0,{icon:'+',color:'#4ec9b0',label:'New chat\u2026',cls:'tree-act',onClick:function(){POST({type:'newTab'});}}));
    }
    dBox.textContent='';
    var head=document.createElement('div'); head.className='sheet-head';
    head.appendChild(document.createTextNode('Dev Hub'));
    var tools=document.createElement('span'); tools.className='sheet-tools';
    tools.appendChild(headBtn('\u27F3','Refresh history, ports',function(){POST({type:'refreshHistory'});if(tIs('ports'))loadPorts();}));
    tools.appendChild(headBtn('\uD83D\uDCCA','Quota of every plan',function(){openQuota();}));
    tools.appendChild(headBtn('\uD83D\uDCC1','Add project / workspace',function(){manageProjects();}));
    tools.appendChild(headBtn('\u229F','Collapse all',function(){tOpen={'!need':true,'!rec':true};try{localStorage.setItem('devhub.tree',JSON.stringify(tOpen));}catch(e){}renderTree();}));
    tools.appendChild(headBtn('+','New chat',function(){POST({type:'newTab'});}));
    head.appendChild(tools); dBox.appendChild(head);
    var wrap=document.createElement('div'); wrap.className='sheet-filter';
    var input=document.createElement('input'); input.type='text'; input.className='sheet-input'; input.placeholder='Filter\u2026'; input.value=tQuery;
    input.setAttribute('spellcheck','false');
    input.oninput=function(){var had=!!tQuery;tQuery=input.value;renderTree();if(!!tQuery!==had)fillTree();};
    var clear=document.createElement('button'); clear.className='sheet-clear'; clear.type='button'; clear.textContent='\u2715';
    clear.onclick=function(){tQuery='';renderTree();fillTree();};
    wrap.appendChild(input); wrap.appendChild(clear); dBox.appendChild(wrap);
    dBox.appendChild(list);
    if(focus){var ni=dBox.querySelector('.sheet-input');ni.focus();try{ni.setSelectionRange(ni.value.length,ni.value.length);}catch(e){}}
    list.scrollTop=tQuery?0:top;
  }

  /**
   * Kéo từ mép trái để mở, kéo ngược để đóng. Chỉ nhận khi ngón đi ngang hơn dọc: trong khung
   * chat có khối code cuộn ngang được, và cuộn dọc thì tuyệt đối không được đụng.
   * Chú ý: trong tab Safari, gesture mép trái là "back" của trình duyệt và nó thắng — chỉ PWA
   * cài ra home screen mới ăn chắc, nên nút 🕓 vẫn là đường vào chính thức.
   */
  // Vuốt nhẹ (flick) ăn ngay theo hướng ngón, không cần kéo hết nửa khung; ngưỡng vị trí chỉ
  // dùng khi ngón dừng hẳn rồi mới nhả, và đo theo QUÃNG đã kéo nên đóng cũng nhẹ như mở.
  var EDGE=28,AXIS=8,FLICK=0.25,gid=null,gx0=0,gy0=0,gLock=0,gW=0,gDx=0,gVx=0,gPx=0,gPt=0;
  function boxW(){return (dBox&&dBox.offsetWidth)||Math.min(340,Math.round((window.innerWidth||360)*0.82));}
  function onStart(e){
    gid=null; if(sheet||!e.touches||e.touches.length!==1)return;
    var t=e.touches[0]; if(!dOpen&&t.clientX>EDGE)return;
    gid=t.identifier; gx0=t.clientX; gy0=t.clientY; gLock=0; gDx=0; gVx=0; gPx=t.clientX; gPt=e.timeStamp||Date.now();
  }
  function onMove(e){
    if(gid===null)return;
    var t=e.touches&&e.touches[0]; if(!t)return;
    var dx=t.clientX-gx0,dy=t.clientY-gy0;
    if(!gLock){
      if(Math.abs(dx)<AXIS&&Math.abs(dy)<AXIS)return;
      if(Math.abs(dx)<=Math.abs(dy)){gid=null;return;}
      gLock=1; if(!dOpen){showDrawer();fillDrawer();}
      gW=boxW(); dcls(dOpen,true);
    }
    if(e.cancelable)e.preventDefault();
    // Mẫu vận tốc cách nhau >8ms: hai điểm sát nhau chia ra số vô nghĩa, và ngón dừng lại
    // thì gVx cũng phải tụt về 0 chứ không giữ tốc độ cũ.
    var now=e.timeStamp||Date.now(),dt=now-gPt; if(dt>8){gVx=(t.clientX-gPx)/dt; gPx=t.clientX; gPt=now;}
    gDx=dOpen?Math.max(-gW,Math.min(0,dx)):Math.max(0,Math.min(gW,dx));
    var at=(dOpen?gW:0)+gDx;
    dBox.style.transform='translateX('+(at-gW)+'px)';
    drawer.style.setProperty('--d-op',String(at/gW));
  }
  function onEnd(){
    if(gid===null)return; var locked=gLock; gid=null; gLock=0;
    if(!locked)return;
    if(Math.abs(gVx)>FLICK){settle(gVx>0);return;}
    settle(dOpen?gDx>-gW*0.35:gDx>gW*0.35);
  }
  document.addEventListener('touchstart',onStart,{passive:true});
  document.addEventListener('touchmove',onMove,{passive:false});
  document.addEventListener('touchend',onEnd,{passive:true});
  document.addEventListener('touchcancel',onEnd,{passive:true});

  var IMG=/\.(png|jpe?g|gif|webp)$/i;
  // ---------- thao tác session / project (riêng của app; extension làm ở cây bên trái) ----------
  /** Lần thêm workspace/project vừa gửi xong thì làm gì tiếp — server báo lại bằng *Added. */
  var afterAdd=null;
  function sectionHead(t){var h=document.createElement('div');h.className='sheet-section';h.textContent=t;return h;}
  /** Ô nhập một dòng trong sheet: `prompt()` của WKWebView cần UIDelegate mà wry chưa chắc có. */
  function openInput(title,value,placeholder,onSubmit,multi){
    var s=document.getElementById('sheet'); if(!s)return;
    s.textContent=''; s.hidden=false; sheet=s;
    var box=document.createElement('div'); box.className='sheet-box';
    var head=document.createElement('div'); head.className='sheet-head'; head.appendChild(document.createTextNode(title));
    var x=document.createElement('button'); x.className='sheet-x'; x.textContent='\u2715'; x.onclick=closeSheet; head.appendChild(x); box.appendChild(head);
    var wrap=document.createElement('form'); wrap.className='sheet-filter';
    var input=document.createElement(multi?'textarea':'input'); if(!multi)input.type='text'; input.className=multi?'sheet-input sheet-area':'sheet-input'; input.value=value||''; input.placeholder=placeholder||'';
    input.setAttribute('autocapitalize','none'); input.setAttribute('autocorrect','off'); input.setAttribute('spellcheck','false');
    var ok=document.createElement('button'); ok.type='submit'; ok.className='sheet-ok'; ok.textContent='OK';
    wrap.onsubmit=function(ev){ev.preventDefault();var v=input.value;closeSheet();onSubmit(v);};
    // textarea (input text nuốt xuống dòng khi dán script): Enter là xuống dòng, ⌘/Ctrl+Enter mới chạy.
    if(multi)input.onkeydown=function(ev){if(ev.key==='Enter'&&(ev.metaKey||ev.ctrlKey)){ev.preventDefault();wrap.onsubmit(ev);}};
    wrap.appendChild(input); wrap.appendChild(ok); box.appendChild(wrap); s.appendChild(box);
    s.onclick=function(ev){if(ev.target===s)closeSheet();};
    setTimeout(function(){try{input.focus();input.select();}catch(e){}},30);
  }
  function copyText(label,text){
    try{ if(navigator.clipboard&&navigator.clipboard.writeText){navigator.clipboard.writeText(text).then(function(){},function(){prompt(label,text);});return;} }catch(e){}
    prompt(label,text);
  }
  function sessionActions(x){
    var key=x.provider+'|'+x.nativeSessionId,items=[{label:'Open',value:'open'},{label:'Rename\u2026',value:'rename'}];
    if(x.status==='running')items.push({label:'Stop',value:'stop'});
    if(sNeed(x)&&!x.asking)items.push({label:'Done \u2014 take it off \u201CNeeds you\u201D',value:'done'});
    items.push({label:'Copy session ID',description:x.nativeSessionId.slice(0,13),value:'copy'});
    openSheet(sName(x),items,function(it){
      if(it.value==='open'){settle(false);openPicked({value:key});}
      else if(it.value==='rename')openInput('Rename chat (empty = first prompt)',sName(x),'',function(v){POST({type:'renameSession',provider:x.provider,id:x.nativeSessionId,name:v});});
      else if(it.value==='done')clearNeed(x);
      else if(it.value==='stop')POST({type:'stopSession',provider:x.provider,id:x.nativeSessionId});
      else if(it.value==='copy')copyText('Session ID',x.nativeSessionId);
    });
  }
  function manageProjects(){
    state().then(function(s){
      var byWs={}; for(var i=0;i<s.workspaces.length;i++)byWs[s.workspaces[i].id]=s.workspaces[i].name;
      var items=[{label:'+ Add project\u2026',value:'__add__'},{label:'+ New workspace\u2026',value:'__ws__'}].concat(
        s.projects.map(function(p){return {label:p.name,description:byWs[p.workspaceId]||'',value:p.id,p:p};}));
      openSheet('Projects',items,function(it){
        if(it.value==='__add__')addProject();
        else if(it.value==='__ws__')openInput('New workspace','','Work / Personal',function(v){if(v.trim())POST({type:'addWorkspace',name:v});});
        else projectActions(it.p,byWs[it.p.workspaceId]||'');
      });
    });
  }
  function projectActions(p,wsName){
    openSheet(p.name,[{label:'New Claude chat',value:'claude'},{label:'New Codex chat',value:'codex'},{label:'Reveal in Finder',value:'reveal'},{label:'Chrome profile\u2026',description:p.chromeProfile||'Default browser',value:'chrome'},
      {label:'Rename workspace \u201C'+wsName+'\u201D\u2026',value:'rws'},{label:'Remove from Dev Hub\u2026',description:p.rootPath,value:'rm'}],function(it){
      if(it.value==='claude'||it.value==='codex')POST({type:'openProject',projectId:p.id,provider:it.value});
      else if(it.value==='reveal')POST({type:'revealProject',projectId:p.id});
      else if(it.value==='chrome')openInput('Chrome profile for '+p.name,p.chromeProfile||'','Profile 1 \u2014 folder name from chrome://version; empty = default browser',function(v){POST({type:'setChromeProfile',projectId:p.id,profile:v});});
      else if(it.value==='rws')openInput('Rename workspace',wsName,'',function(v){if(v.trim())POST({type:'renameWorkspace',workspaceId:p.workspaceId,name:v});});
      else if(it.value==='rm')openSheet('Remove '+p.name+'?',[{label:'Remove',description:'Claude/Codex history on disk is kept',value:'yes'},{label:'Cancel',value:'no'}],
        function(c){if(c.value==='yes')POST({type:'removeProject',projectId:p.id});});
    });
  }
  /** Gợi ý repo chưa đăng ký dưới ~/Projects; hoặc gõ đường dẫn. Sau đó chọn workspace. */
  function addProject(){
    choices('folders').then(function(items){
      openSheet('Add project',[{label:'Type a path\u2026',value:'__path__'}].concat(items),function(it){
        if(it.value==='__path__')openInput('Folder path','~/Projects/','~/Projects/my-repo',function(v){if(v.trim())pickWorkspace(v.trim());});
        else pickWorkspace(it.value);
      });
    });
  }
  function pickWorkspace(path){
    state().then(function(s){
      var items=s.workspaces.map(function(w){return {label:w.name,value:w.id};}).concat([{label:'+ New workspace\u2026',value:'__ws__'}]);
      var add=function(wsId){afterAdd=function(x){if(x.project)POST({type:'openProject',projectId:x.project.id});};POST({type:'addProject',workspaceId:wsId,path:path});};
      openSheet('Workspace for '+path.split('/').pop(),items,function(it){
        if(it.value!=='__ws__'){add(it.value);return;}
        openInput('New workspace','','',function(v){if(!v.trim())return;afterAdd=function(x){if(x.workspace)add(x.workspace.id);};POST({type:'addWorkspace',name:v});});
      });
    });
  }
  // ---------- ports ----------
  /** Một dòng cho mỗi cổng; mô tả là nhóm (project/thư mục) để ô lọc gõ tên repo là ra. */
  function pickPorts(note){
    fetch('/api/ports').then(function(r){return r.json();}).then(function(d){
      var items=[];
      (d.groups||[]).forEach(function(g){(g.procs||[]).forEach(function(p){(p.ports||[]).forEach(function(port){
        items.push({label:(g.pinned?'\uD83D\uDCCC ':'')+':'+port+'  '+p.command,description:(g.pinned?p.group:g.name)||'',value:String(port),port:port,proc:p,pinned:g.pinned});
      });});});
      openSheet('Ports',items,portActions,false,note);
    }).catch(function(){inbound({type:'error',message:'Could not scan ports.'});});
  }
  function portActions(it){
    var p=it.proc,port=it.port;
    openSheet(':'+port+' \u00B7 '+p.command,[{label:'Open in browser',value:'open'},{label:'Copy port',value:'copy'},
      {label:it.pinned?'Unpin':'Pin to top',value:'pin'},{label:'Kill\u2026',description:'pid '+p.pid,value:'kill'}],function(c){
      // Trên điện thoại "localhost" là chính cái điện thoại: mở theo host đang xem trang này.
      if(c.value==='open')window.open('http://'+(window.location.hostname||'localhost')+':'+port,'_blank');
      else if(c.value==='copy')copyText('Port',String(port));
      else if(c.value==='pin')POST({type:'pinPort',port:port,on:!it.pinned});
      // Nhầm một cái là chết ControlCenter/Code Helper, không undo được ⇒ hỏi lại.
      else if(c.value==='kill')openSheet('Kill '+p.command+' (pid '+p.pid+') on :'+port+'?',[{label:'Kill',description:p.cwd||'(no cwd)',value:'yes'},{label:'Cancel',value:'no'}],
        function(k){if(k.value==='yes')POST({type:'killPort',pid:p.pid,port:port});});
    });
  }
  function portKilled(x){
    if(!x.alive){pickPorts('\u2713 :'+x.port+' killed');return;}
    openSheet('pid '+x.pid+' still running after SIGTERM',[{label:'Force kill',value:'yes'},{label:'Leave it',value:'no'}],
      function(k){if(k.value==='yes')POST({type:'killPort',pid:x.pid,port:x.port,force:true});});
  }
  /** Bot terminal: status chạy lệnh `status` của từng bot (song song, tối đa 8 s) nên mở chậm hơn Ports. */
  function pickAgents(note){
    fetch('/api/agents').then(function(r){return r.json();}).then(function(d){
      var items=(d.agents||[]).map(function(a){return {label:(a.running?'\u25CF ':'\u25CB ')+a.name,description:a.detail,agent:a};});
      openSheet('Agents',items,function(it){agentMenu(it.agent);},false,note||(items.length?'':'Add bots under "agents" in config.json.'));
    }).catch(function(){inbound({type:'error',message:'Could not read agents.'});});
  }
  function agentMenu(a){
    var items=[];
    if(a.kind!=='http')items.push({label:'Threads',value:'threads'});
    items.push(a.running?{label:'Stop\u2026',value:'stop'}:{label:'Start',value:'start'});
    if(a.running)items.push({label:'Restart\u2026',value:'restart'});
    items.push({label:'Logs',description:'last 3 s of output',value:'logs'});
    openSheet(a.name+' \u00B7 '+a.detail,items,function(c){
      if(c.value==='threads'){agentThreads(a,30);return;}
      // Stop/restart cắt ngang bot đang trả lời người khác ⇒ hỏi lại; start thì không hại gì.
      if(c.value==='stop'||c.value==='restart'){openSheet(c.label.replace('\u2026','')+' '+a.name+'?',[{label:c.label.replace('\u2026',''),description:a.cwd,value:'yes'},{label:'Cancel',value:'no'}],
        function(k){if(k.value==='yes')POST({type:'agentAction',name:a.name,verb:c.value});});return;}
      POST({type:'agentAction',name:a.name,verb:c.value});
    });
  }
  function agentDone(x){
    if(x.verb==='logs'){
      var ls=(x.output||'').split('\n').filter(function(l){return l.trim();}).reverse();
      openSheet('Logs \u00B7 '+x.name+' (newest first)',ls.map(function(l){return {label:l};}),function(){},true,ls.length?'':'(no output)');
      return;
    }
    var st=x.status||{};
    pickAgents((x.ok?'\u2713 ':'\u2717 ')+x.name+' '+x.verb+(x.ok?'':' failed')+' \u2014 '+(st.detail||'')+(x.ok||!x.output?'':'\n'+x.output.split('\n').slice(-3).join('\n')));
  }
  function agentThreads(a,limit){
    fetch('/api/agents/threads?name='+encodeURIComponent(a.name)+'&limit='+(limit+1)).then(function(r){return r.json();}).then(function(d){
      var names=d.names||{},nm=function(v){return v?(names[v]||v):'';},rows=d.threads||[];
      var items=rows.slice(0,limit).map(function(t){
        var bits=[nm(t.channel),nm(t.user),t.at?new Date(t.at).toLocaleString():''].filter(function(b){return b;});
        return {label:t.title,description:bits.join(' \u00B7 '),id:t.id};
      });
      if(rows.length>limit)items.push({label:'Show more\u2026',more:true});
      openSheet(a.name+' \u00B7 threads',items,function(it){if(it.more)agentThreads(a,limit+30);else copyText('Thread id',it.id);},false,d.error||(rows.length?'Tap a thread to copy its id.':''));
    }).catch(function(){inbound({type:'error',message:'Could not read threads.'});});
  }
  /** Badge trên ⚙ khi có CLI tụt version — chỗ duy nhất app nhắc chuyện này, nên phải thấy mà không cần mở. */
  var cliDrifts=[];
  function markMore(){var b=document.getElementById('more-btn');if(b)b.textContent=cliDrifts.length?'\u2699\u2191':'\u2699';}
  function pickMore(note){
    var items=[];
    if(!isDesk()){items.push({label:'\uD83D\uDD13 Unlock Mac',value:'unlock'},{label:'\uD83D\uDCCA Quota',value:'quota'},{label:'\uD83D\uDCC1 Projects',value:'projects'},{label:'\uD83D\uDD0C Ports',value:'ports'},{label:'\uD83E\uDD16 Agents',value:'agents'},{label:'>_ Run a command',value:'term'});if(sqlOn())items.push({label:'\uD83D\uDDC4 SQL',value:'sql'});}
    items.push({label:'VPN',value:'vpn'},{label:'2FA codes',value:'totp'});
    cliDrifts.forEach(function(d){items.push({label:'Update '+d.provider+' CLI',description:d.installed+' \u2192 '+d.latest,value:'cli',drift:d});});
    items.push({label:'Sign out other devices\u2026',description:'every other phone/browser must enter the passcode again',value:'rotate'});
    openSheet('More',items,function(it){
      if(it.value==='vpn')pickVpn();else if(it.value==='totp')pickTotp();
      else if(it.value==='quota')openQuota();else if(it.value==='projects')manageProjects();else if(it.value==='ports')pickPorts();else if(it.value==='agents')pickAgents();else if(it.value==='term')pickTerminal();else if(it.value==='sql')openSql();
      // Server chỉ gõ khi màn đang khoá thật; mất ~5–15 s (bật màn, đăng nhập VNC, chờ mở).
      else if(it.value==='unlock'){POST({type:'unlockMac'});pickMore('Unlocking the Mac\u2026');}
      // Không tự chạy npm: lệnh cài global phải được nhìn thấy trước khi chạy.
      else if(it.value==='cli')openSheet('Run this?',[{label:it.drift.command,description:'runs in a login shell; may take a minute',value:'yes'},{label:'Copy command',value:'copy'},{label:'Cancel',value:'no'}],function(k){
        if(k.value==='yes')POST({type:'cliUpdate',provider:it.drift.provider});else if(k.value==='copy')copyText('Command',it.drift.command);},true);
      else if(it.value==='rotate')openSheet('Sign out every other device?',[{label:'Sign out others',description:'this window stays signed in',value:'yes'},{label:'Cancel',value:'no'}],function(k){
        if(k.value!=='yes')return;
        fetch('/api/rotate-token?c='+encodeURIComponent(clientId||''),{method:'POST'}).then(function(r){pickMore(r.status===204?'\u2713 Other devices signed out':'\u2717 Could not rotate ('+r.status+')');});
      });
    },false,note);
  }
  function pickVpn(note){
    fetch('/api/vpn').then(function(r){return r.json();}).then(function(d){
      var items=(d.vpn||[]).map(function(v){return {label:(v.connected?'\uD83D\uDEE1 ':'\u25CB ')+v.name,description:v.detail,v:v};});
      openSheet('VPN',items,function(it){
        var v=it.v;
        if(v.connected){openSheet('Disconnect '+v.name+'?',[{label:'Disconnect',value:'yes'},{label:'Cancel',value:'no'}],function(k){if(k.value==='yes'){POST({type:'vpnDown',name:v.name});pickVpn('Disconnecting '+v.name+'\u2026');}});return;}
        openInput(v.name+' \u2014 OTP','','6 digits from the authenticator',function(otp){
          otp=(otp||'').trim();if(!/^\d{4,8}$/.test(otp)){pickVpn('\u2717 OTP must be 4\u20138 digits');return;}
          POST({type:'vpnUp',name:v.name,otp:otp});pickVpn('Connecting '+v.name+'\u2026 (up to a minute)');
        });
      },false,note||(items.length?'':'Add profiles under "vpn" in config.json.'));
    }).catch(function(){inbound({type:'error',message:'Could not read VPN status.'});});
  }
  function vpnDone(x){
    var st=x.status||{};
    pickVpn((x.ok?'\u2713 ':'\u2717 ')+x.name+' '+x.verb+' \u2014 '+(st.detail||'')+(x.warning?'\n\u26A0 '+x.warning:'')+(!x.ok&&x.output?'\n'+x.output:''));
  }
  /** Ô chạy lệnh một phát (không PTY): dán lệnh → chạy ở thư mục project đang mở (không có thì ~) → xem output.
   *  Lệnh gần đây nằm ở localStorage của MÁY ĐANG XEM — điện thoại và desktop giữ danh sách riêng. */
  var TERM_KEY='devhub.recentCommands';
  function recentCommands(){try{return JSON.parse(localStorage.getItem(TERM_KEY)||'[]');}catch(e){return [];}}
  function runCommand(cmd){
    cmd=(cmd||'').trim(); if(!cmd)return;
    var r=recentCommands().filter(function(c){return c!==cmd;}); r.unshift(cmd);
    try{localStorage.setItem(TERM_KEY,JSON.stringify(r.slice(0,20)));}catch(e){}
    POST({type:'runCommand',cmd:cmd});
    pickTerminal('Running\u2026 (up to 5 min) \u2014 '+cmd.split('\n')[0]);
  }
  function pickTerminal(note){
    var items=[{label:'+ New command\u2026',value:'new'}].concat(recentCommands().map(function(c){return {label:c,value:'run',cmd:c};}));
    openSheet('Run a command',items,function(it){
      if(it.value==='new'){openInput('Command','','paste here \u2014 \u2318Enter runs',runCommand,true);return;}
      openSheet(it.cmd.split('\n')[0],[{label:'Run',value:'run'},{label:'Edit\u2026',value:'edit'},{label:'Copy',value:'copy'}],function(k){
        if(k.value==='run')runCommand(it.cmd);else if(k.value==='edit')openInput('Command',it.cmd,'',runCommand,true);else copyText('Command',it.cmd);});
    },false,note||'Runs in the open project\u2019s folder (else ~) with your login shell. No terminal input: prompts get EOF.');
  }
  function commandDone(x){
    var mark=x.timedOut?'\u23F1 ':(x.ok?'\u2713 ':'\u2717 ');
    showText({title:mark+x.cmd.split('\n')[0]+' \u00B7 '+x.cwd.split('/').pop(),path:x.cwd,text:(x.output||'(no output)')+(x.timedOut?'\n\u2014 killed after 5 min':'')},0);
  }
  // ---------- terminal (panel dưới, desktop) ----------
  /**
   * Như terminal của VS Code: shell thật trên PTY phía app (term.rs), vẽ bằng xterm.js nạp lười lần mở đầu. Ẩn panel
   * hay tải lại trang không giết shell — lần mở sau gắn lại và nhận scrollback. Đóng hẳn: nút 🗑 hoặc `exit`.
   */
  var termRoot='',termP=null,termList=[],termCur=null,termLib=null,TERM_OPEN='devhub.termOpen',TERM_H='devhub.termH';
  function termLoad(){
    if(termLib)return termLib;
    function add(tag,src){return new Promise(function(ok,bad){var e=document.createElement(tag);
      if(tag==='link'){e.rel='stylesheet';e.href=src;}else e.src=src; e.onload=ok; e.onerror=bad; document.head.appendChild(e);});}
    var v=(document.querySelector('meta[name="devhub-build"]')||{}).content||'',nonce=(document.querySelector('meta[name="devhub-nonce"]')||{}).content||'';
    // xterm tự tạo <style> (theme, cỡ ô) mà CSP chỉ nhận thẻ mang nonce. Trang này không tự tạo <style> ở đâu khác.
    if(nonce&&!document.__styleNonce){document.__styleNonce=1;var ce=Document.prototype.createElement;
      Document.prototype.createElement=function(tag){var e=ce.apply(this,arguments);if(String(tag).toLowerCase()==='style')e.nonce=nonce;return e;};}
    termLib=Promise.all([add('link','/assets/xterm.css?v='+v),add('script','/assets/xterm.js?v='+v)]).then(function(){return add('script','/assets/xterm-fit.js?v='+v);});
    termLib.catch(function(){termLib=null;}); return termLib;
  }
  function termTheme(){
    var cs=getComputedStyle(document.body),g=function(k,d){return (cs.getPropertyValue(k)||'').trim()||d;},dark=!document.body.classList.contains('vscode-light');
    return {background:g('--vscode-editor-background',dark?'#1e1e1e':'#ffffff'),foreground:g('--vscode-editor-foreground',dark?'#cccccc':'#333333'),
      cursor:g('--accent','#d97757'),selectionBackground:dark?'rgba(120,140,170,.4)':'rgba(80,120,200,.25)'};
  }
  function termPanel(){
    if(termP)return termP;
    termP=document.createElement('div'); termP.id='term-panel';
    var grip=document.createElement('div'); grip.id='term-grip'; termP.appendChild(grip);
    var bar=document.createElement('div'); bar.className='term-bar';
    var tl=document.createElement('div'); tl.className='term-tabs'; bar.appendChild(tl);
    function btn(t,title,fn){var b=document.createElement('button');b.className='term-btn';b.textContent=t;b.title=title;b.onclick=fn;bar.appendChild(b);return b;}
    btn('+','New terminal',function(){termNew();});
    var sp=document.createElement('span'); sp.className='spacer'; bar.appendChild(sp);
    btn('\uD83D\uDDD1','Kill terminal',function(){if(termCur)fetch('/api/term/kill',{method:'POST',body:JSON.stringify({id:termCur.id})});});
    btn('\u00D7','Hide panel (shells keep running) \u2014 \u2303`',function(){termShow(false);});
    termP.appendChild(bar);
    var body=document.createElement('div'); body.className='term-body'; termP.appendChild(body); termP._body=body; termP._tabs=tl;
    // Gõ trong terminal không được chạm phím tắt của trang (Esc đóng sheet, ⌘⇧[ …); ⌘B/⌘Q vẫn đi qua.
    termP.addEventListener('keydown',function(e){if(!e.metaKey)e.stopPropagation();});
    try{var h0=+localStorage.getItem(TERM_H);if(h0)document.documentElement.style.setProperty('--term-h',h0+'px');}catch(e){}
    grip.onmousedown=function(e){
      if(e.button!==0)return; e.preventDefault(); grip.classList.add('on'); document.body.classList.add('term-resizing');
      function hOf(y){return Math.round(Math.max(90,Math.min(window.innerHeight-y,window.innerHeight-200)));}
      function mv(ev){document.documentElement.style.setProperty('--term-h',hOf(ev.clientY)+'px');}
      function up(ev){document.removeEventListener('mousemove',mv,true);document.removeEventListener('mouseup',up,true);
        grip.classList.remove('on');document.body.classList.remove('term-resizing');try{localStorage.setItem(TERM_H,String(hOf(ev.clientY)));}catch(e){}}
      document.addEventListener('mousemove',mv,true);document.addEventListener('mouseup',up,true);
    };
    if(window.ResizeObserver)new ResizeObserver(function(){termFit();}).observe(body);
    document.body.appendChild(termP); return termP;
  }
  function termFit(){var t=termCur;if(!t||!termP||!document.body.classList.contains('term-open'))return;try{t.fit.fit();}catch(e){}}
  function termTabs(){
    var tl=termP._tabs; tl.textContent='';
    termList.forEach(function(t,i){
      var b=document.createElement('div'); b.className='term-tab'+(t===termCur?' on':''); b.title=t.cwd;
      b.textContent=(i+1)+': '+(t.cwd.replace(/\/+$/,'').split('/').pop()||'~'); b.onclick=function(){termSelect(t);}; tl.appendChild(b);
    });
  }
  function termSelect(t){
    termCur=t; termList.forEach(function(o){o.view.style.display=o===t?'':'none';});
    termTabs(); termFit(); if(t)try{t.x.focus();}catch(e){}
  }
  function termAttach(info){
    var view=document.createElement('div'); view.className='term-view'; termP._body.appendChild(view);
    var x=new window.Terminal({fontFamily:'Menlo, Monaco, "SF Mono", monospace',fontSize:12.5,lineHeight:1.15,cursorBlink:true,scrollback:5000,theme:termTheme(),allowProposedApi:false});
    var fit=new window.FitAddon.FitAddon(); x.loadAddon(fit); x.open(view);
    var t={id:info.id,cwd:info.cwd,x:x,fit:fit,view:view,ws:null}; termList.push(t);
    var enc=new TextEncoder();
    x.onData(function(d){if(t.ws&&t.ws.readyState===1)t.ws.send(enc.encode(d));});
    x.onResize(function(s){if(t.ws&&t.ws.readyState===1)t.ws.send(JSON.stringify({resize:[s.cols,s.rows]}));});
    function connect(){
      var ws=new WebSocket((location.protocol==='https:'?'wss://':'ws://')+location.host+'/api/term/ws?id='+t.id); ws.binaryType='arraybuffer'; t.ws=ws;
      // Gắn lại = scrollback phát lại từ đầu ⇒ xoá màn cũ trước để khỏi in hai lần.
      ws.onopen=function(){x.reset(); ws.send(JSON.stringify({resize:[x.cols,x.rows]}));};
      ws.onmessage=function(e){x.write(new Uint8Array(e.data));};
      ws.onclose=function(){if(t.ws!==ws)return; t.ws=null;
        fetch('/api/term').then(function(r){return r.json();}).then(function(l){
          if(l.some(function(o){return o.id===t.id;})){setTimeout(function(){if(!t.ws&&termList.indexOf(t)>=0)connect();},800);return;}
          termDrop(t);
        }).catch(function(){setTimeout(function(){if(!t.ws&&termList.indexOf(t)>=0)connect();},2000);});
      };
    }
    connect(); return t;
  }
  // Shell đã thoát (exit/kill): bỏ tab; hết tab thì gập panel — mở lại sẽ tạo shell mới.
  function termDrop(t){
    var i=termList.indexOf(t); if(i<0)return; termList.splice(i,1); try{t.x.dispose();}catch(e){} t.view.remove();
    if(termCur===t)termSelect(termList[i]||termList[i-1]||null); else termTabs();
    if(!termList.length)termShow(false);
  }
  function termNew(){
    return termLoad().then(function(){
      return fetch('/api/term',{method:'POST',body:JSON.stringify({cwd:termRoot||'~',cols:termCur?termCur.x.cols:100,rows:termCur?termCur.x.rows:16})});
    }).then(function(r){if(!r.ok)throw new Error('spawn');return r.json();}).then(function(info){termSelect(termAttach(info));});
  }
  function termShow(on){
    try{localStorage.setItem(TERM_OPEN,on?'1':'0');}catch(e){}
    if(!on){document.body.classList.remove('term-open');var i=document.getElementById('input');if(i)try{i.focus();}catch(e){}return;}
    termPanel(); document.body.classList.add('term-open');
    termLoad().then(function(){
      if(termList.length){termSelect(termCur||termList[0]);return;}
      // Gắn lại các shell còn sống (trang vừa tải lại); không có thì mở một cái ở project đang xem.
      return fetch('/api/term').then(function(r){return r.json();}).then(function(l){
        if(!l.length)return termNew();
        l.forEach(function(o){if(!termList.some(function(t){return t.id===o.id;}))termAttach(o);}); termSelect(termList[termList.length-1]);
      });
    }).catch(function(){termShow(false);});
  }
  function termToggle(){termShow(!document.body.classList.contains('term-open'));}
  if(isDesk()){
    document.addEventListener('keydown',function(e){if(e.ctrlKey&&!e.metaKey&&!e.altKey&&e.code==='Backquote'){e.preventDefault();e.stopPropagation();termToggle();}},true);
    try{if(localStorage.getItem(TERM_OPEN)==='1')setTimeout(function(){termShow(true);},0);}catch(e){}
  }
  // ---------- Quota ----------
  /** Mọi gói một chỗ, luôn là % CÒN LẠI như các vòng cạnh ô chat. Số lần trước hiện ngay, acc nào đọc xong thì vẽ lại. */
  var quotaPane=null;
  function closeQuota(){if(quotaPane){clearInterval(quotaPane.timer);quotaPane.remove();quotaPane=null;}}
  function qClock(t){var d=new Date(t),gap=Math.abs(t-Date.now())/3600000,clock=d.toLocaleTimeString([],{hour:'2-digit',minute:'2-digit'});
    // Trong một tuần thì thứ là đủ; thêm ngày tháng là dòng này rớt xuống hai dòng trên điện thoại.
    return gap<20?clock:d.toLocaleDateString([],gap<160?{weekday:'short'}:{day:'numeric',month:'short'})+' '+clock;}
  function qMeter(label,w){
    var m=el('div','q-meter'),t=el('div','q-line');t.appendChild(el('span','q-lab',label));m.appendChild(t);
    if(!w){t.appendChild(el('span','q-pct none','\u2014'));return m;}
    var left=w.left/100;t.appendChild(el('span','q-pct',(left<0.1?'\u26A0 ':'')+Math.round(w.left)+'%'));
    var bar=el('div','q-bar'),fill=el('div','q-fill');fill.style.width=w.left+'%';fill.style.background=ringColor(left);bar.appendChild(fill);
    bar.setAttribute('role','meter');bar.setAttribute('aria-valuemin','0');bar.setAttribute('aria-valuemax','100');bar.setAttribute('aria-valuenow',String(w.left));bar.setAttribute('aria-label',label+' left');
    m.appendChild(bar);
    if(w.resetsAt){var r=el('div','q-line q-reset');r.appendChild(el('span',null,'resets '+qClock(w.resetsAt)));r.appendChild(el('span',null,qIn(w.resetsAt-Date.now())));m.appendChild(r);}
    return m;
  }
  function qIn(ms){var h=ms/3600000;return h<24?inWords(ms):Math.floor(h/24)+'d '+Math.floor(h%24)+'h';}
  function openQuota(){
    if(quotaPane){quotaPane.focus();return;}
    var P=quotaPane=el('div','sqlpane qpane');P.id='quotapane';P.tabIndex=-1;P.setAttribute('role','dialog');P.setAttribute('aria-label','Quota');
    var top=el('div','sql-top'),re=headBtn('\u27F3','Ask every plan again',function(){load('force');});
    top.appendChild(el('b',null,'Quota'));top.appendChild(el('span','q-sub','% left'));top.appendChild(el('span','spacer'));top.appendChild(re);top.appendChild(headBtn('\u2715','Close (Esc)',closeQuota));
    var list=el('div','q-list'),cur=null;list.appendChild(el('div','sheet-empty','Loading\u2026'));P.appendChild(top);P.appendChild(list);document.body.appendChild(P);P.focus();
    P.draw=function(q){
      cur=q;list.textContent='';
      (q.accounts||[]).forEach(function(a){
        var gs=a.groups||(a.text?[]:[{}]),state=a.busy?'updating\u2026':a.at?(a.via==='chat'?'from a chat, ':'')+qClock(a.at):a.chatOnly?'':'not read yet';
        var row=el('section','q-row'),h=el('div','q-head');h.appendChild(el('span','q-name',a.name));if(a.plan)h.appendChild(el('span','q-plan',a.plan));
        h.appendChild(el('span','q-at',state));row.appendChild(h);
        gs.forEach(function(g){if(g.label)row.appendChild(el('div','q-group',g.label));
          var ms=el('div','q-meters');ms.appendChild(qMeter('5 hours',g.h5));ms.appendChild(qMeter('Week',g.d7));row.appendChild(ms);});
        if(a.text)row.appendChild(el('div','q-text',a.text));
        if(a.chatOnly)row.appendChild(el('div','q-note','This login does not report its limits; the numbers come from its latest chat.'));
        if(a.error)row.appendChild(el('div','q-note err','\u26A0 Could not refresh: '+a.error));
        list.appendChild(row);
      });
    };
    function load(how){fetch('/api/quota?refresh='+how).then(function(r){if(!r.ok)throw 0;return r.json();}).then(function(q){if(quotaPane===P)P.draw(q);})
      .catch(function(){if(quotaPane===P&&!cur){list.textContent='';list.appendChild(el('div','sheet-empty','Could not read the quota.'));}});}
    // Đồng hồ đếm ngược tới giờ reset.
    P.timer=setInterval(function(){if(cur)P.draw(cur);},60000);
    load('1');
  }
  // ---------- SQL (config.json `sql`) ----------
  /**
   * Pane phủ toàn màn: env + DB ở trên, list table bên trái, ô SQL + kết quả bên phải. Mọi câu đi
   * `/api/sql` → lệnh khai trong config (read-only phía bên kia). Không có `USE` nên câu gợi ý luôn
   * ghi `db.table`. Mỗi câu ~3 s qua bastion: DB/table/cột cache theo env trong phiên.
   */
  var sqlCfg=null,sqlPane=null,SQLK='devhub.sql',sqlCache={},sqlSeq=0;
  fetch('/api/sql').then(function(r){return r.json();}).then(function(c){sqlCfg=c;if(c.enabled&&docked)renderTree();}).catch(function(){});
  function sqlOn(){return !!(sqlCfg&&sqlCfg.enabled);}
  function sqlPref(){try{return JSON.parse(localStorage.getItem(SQLK)||'{}');}catch(e){return {};}}
  function sqlSave(p){try{localStorage.setItem(SQLK,JSON.stringify(p));}catch(e){}}
  function sqlQuery(env,q){return fetch('/api/sql',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({env:env,sql:q})})
    .then(function(r){return r.json();}).catch(function(){return {ok:false,error:'Dev Hub unreachable'};});}
  function sqlStr(s){return "'"+String(s).replace(/'/g,"''")+"'";}
  function el(tag,cls,txt){var e=document.createElement(tag);if(cls)e.className=cls;if(txt!=null)e.textContent=txt;return e;}
  function closeSql(){if(sqlPane){sqlPane.remove();sqlPane=null;}}
  var SQL_KW='SELECT FROM WHERE AND OR NOT NULL IS IN LIKE BETWEEN ORDER BY GROUP HAVING LIMIT OFFSET JOIN LEFT RIGHT INNER ON AS DISTINCT COUNT SUM AVG MIN MAX DESC ASC SHOW TABLES INDEX DESCRIBE EXPLAIN WITH UNION ALL CASE WHEN THEN ELSE END NOW DATE_SUB INTERVAL DAY'.split(' ');
  function openSql(){
    if(!sqlOn())return;
    if(sqlPane){sqlPane.querySelector('textarea').focus();return;}
    var pref=sqlPref(),P=sqlPane=el('div','sqlpane');P.id='sqlpane';
    var top=el('div','sql-top');top.appendChild(el('b',null,'SQL'));
    var envSel=el('select','sql-sel');sqlCfg.envs.forEach(function(v){var o=el('option',null,v);o.value=v;envSel.appendChild(o);});
    if(pref.env&&sqlCfg.envs.indexOf(pref.env)>=0)envSel.value=pref.env;
    var dbSel=el('select','sql-sel');
    var x=el('button','sheet-x','✕');x.title='Close (Esc)';x.onclick=closeSql;
    top.appendChild(envSel);top.appendChild(dbSel);top.appendChild(el('span','spacer'));top.appendChild(x);
    var body=el('div','sql-body'),side=el('div','sql-side'),main=el('div','sql-main');
    var filt=el('input','sql-filter');filt.placeholder='Filter tables…';filt.setAttribute('spellcheck','false');filt.setAttribute('autocapitalize','none');
    var tlist=el('div','sql-tables');side.appendChild(filt);side.appendChild(tlist);
    var edw=el('div','sql-edw'),ed=el('textarea','sql-ed'),pop=el('div','sql-pop');pop.hidden=true;
    ed.rows=5;ed.setAttribute('spellcheck','false');ed.setAttribute('autocapitalize','none');ed.setAttribute('autocorrect','off');
    ed.value=pref.last||'SHOW DATABASES';edw.appendChild(ed);edw.appendChild(pop);
    var bar=el('div','sql-bar'),sugg=el('span','sql-sugg'),run=el('button','chip','Run ⌘⏎');
    bar.appendChild(sugg);bar.appendChild(el('span','spacer'));bar.appendChild(run);
    var stat=el('div','sql-stat'),res=el('div','sql-res');
    main.appendChild(edw);main.appendChild(bar);main.appendChild(stat);main.appendChild(res);
    body.appendChild(side);body.appendChild(main);P.appendChild(top);P.appendChild(body);document.body.appendChild(P);
    var cur=null;
    function tables(){return sqlCache[envSel.value+'|'+dbSel.value]||[];}
    function suggest(t){
      sugg.textContent='';var db=dbSel.value;if(!db)return;var n=t?db+'.'+t:db+'.<table>';
      [['SELECT *','SELECT * FROM '+n+' LIMIT 100'],['COUNT','SELECT COUNT(*) FROM '+n],['DESC','DESC '+n],['INDEX','SHOW INDEX FROM '+n]].forEach(function(s){
        var b=el('button','chip ghost',s[0]);b.title=s[1];b.onclick=function(){ed.value=s[1];ed.focus();refs();};sugg.appendChild(b);});
    }
    function drawTables(){
      var rows=tables();tlist.textContent='';var f=filt.value.toLowerCase();
      rows.forEach(function(r){if(f&&r[0].toLowerCase().indexOf(f)<0)return;
        var b=el('button','sql-t'+(r[0]===cur?' on':''));b.appendChild(el('span',null,r[0]));b.appendChild(el('span','sql-n',r[1]==='NULL'?'':r[1]));
        b.title=r[0]+' · ~'+r[1]+' rows (estimate)';
        b.onclick=function(){cur=r[0];ed.value='SELECT * FROM '+dbSel.value+'.'+r[0]+' LIMIT 100';suggest(r[0]);drawTables();ed.focus();refs();};
        tlist.appendChild(b);});
      if(!tlist.firstChild)tlist.appendChild(el('div','sheet-empty',rows.length?'No match.':'No tables.'));
    }
    filt.oninput=drawTables;
    function loadTables(){
      var env=envSel.value,db=dbSel.value,k=env+'|'+db;cur=null;suggest(null);if(!db)return;
      pref.db=pref.db||{};pref.db[env]=db;sqlSave(pref);
      if(sqlCache[k]){drawTables();return;}
      tlist.textContent='';tlist.appendChild(el('div','sheet-empty','Loading…'));
      sqlQuery(env,'SELECT TABLE_NAME, TABLE_ROWS FROM information_schema.TABLES WHERE TABLE_SCHEMA='+sqlStr(db)+' ORDER BY TABLE_NAME').then(function(r){
        if(envSel.value!==env||dbSel.value!==db)return;
        if(!r.ok){tlist.textContent='';tlist.appendChild(el('div','sheet-empty',r.error));return;}
        sqlCache[k]=r.rows;drawTables();refs();});
    }
    function pickDefault(dbs){
      // Config `defaultDb` là regex (vd snapshot theo ngày): nhiều DB khớp ⇒ lấy tên lớn nhất.
      var re=null;try{if(sqlCfg.defaultDb)re=new RegExp(sqlCfg.defaultDb);}catch(e){}
      return re?dbs.filter(function(d){return re.test(d);}).sort().pop():null;
    }
    function loadDbs(){
      var env=envSel.value;pref.env=env;sqlSave(pref);dbSel.textContent='';tlist.textContent='';
      var fill=function(dbs){dbSel.textContent='';dbs.forEach(function(d){var o=el('option',null,d);o.value=d;dbSel.appendChild(o);});
        var want=(pref.db||{})[env];if(!(want&&dbs.indexOf(want)>=0))want=pickDefault(dbs);if(want)dbSel.value=want;loadTables();};
      if(sqlCache[env]){fill(sqlCache[env]);return;}
      tlist.appendChild(el('div','sheet-empty','Loading databases…'));
      sqlQuery(env,'SHOW DATABASES').then(function(r){
        if(envSel.value!==env)return;
        if(!r.ok){tlist.textContent='';tlist.appendChild(el('div','sheet-empty',r.error));return;}
        var sys={information_schema:1,mysql:1,performance_schema:1,sys:1};
        sqlCache[env]=r.rows.map(function(x){return x[0];}).filter(function(d){return !sys[d];});fill(sqlCache[env]);});
    }
    // ----- auto suggest -----
    /** Cột lấy theo từng table XUẤT HIỆN trong câu (sau FROM/JOIN/DESC…), không tải cả DB: 300+ table ×
     *  vài chục cột vượt trần 2000 dòng của /api/sql, còn GROUP_CONCAT thì cắt ở 1024 byte. */
    var colWait={};
    function cols(db,t){return sqlCache['c|'+envSel.value+'|'+db+'|'+t];}
    function needCols(db,t){
      var env=envSel.value,k='c|'+env+'|'+db+'|'+t;if(sqlCache[k]||colWait[k])return;colWait[k]=1;
      sqlQuery(env,'SELECT COLUMN_NAME FROM information_schema.COLUMNS WHERE TABLE_SCHEMA='+sqlStr(db)+' AND TABLE_NAME='+sqlStr(t)+' ORDER BY ORDINAL_POSITION').then(function(r){
        delete colWait[k];if(r.ok){sqlCache[k]=r.rows.map(function(x){return x[0];});if(sqlPane&&document.activeElement===ed)complete();}});
    }
    /** Table nhắc tới trong câu: [db, table, alias]. */
    function refs(){
      var out=[],re=/\b(?:from|join|desc|describe|explain|into)\s+`?([\w$]+)`?(?:\.`?([\w$]+)`?)?(?:\s+(?:as\s+)?([\w$]+))?/gi,m;
      while((m=re.exec(ed.value))){var db=m[2]?m[1]:dbSel.value,t=m[2]||m[1];out.push([db,t,m[3]||'']);needCols(db,t);}
      return out;
    }
    var popItems=[],popI=0;
    function hidePop(){pop.hidden=true;popItems=[];}
    function complete(){
      var before=ed.value.slice(0,ed.selectionStart),m=/[\w$.]*$/.exec(before),word=m?m[0]:'';
      if(!word){hidePop();return;}
      var dot=word.lastIndexOf('.'),head=dot>=0?word.slice(0,dot):'',part=(dot>=0?word.slice(dot+1):word).toLowerCase(),pool=[],rs=refs();
      if(dot>=0){
        if(head===dbSel.value)pool=tables().map(function(r){return {v:r[0],k:'table'};});
        else rs.forEach(function(r){if((r[1]===head||r[2]===head)&&cols(r[0],r[1]))pool=cols(r[0],r[1]).map(function(c){return {v:c,k:'column'};});});
      }else{
        rs.forEach(function(r){(cols(r[0],r[1])||[]).forEach(function(c){pool.push({v:c,k:r[1]});});});
        tables().forEach(function(r){pool.push({v:r[0],k:'table'});});
        (sqlCache[envSel.value]||[]).forEach(function(d){pool.push({v:d,k:'db'});});
        SQL_KW.forEach(function(w){pool.push({v:w,k:'keyword'});});
      }
      var seen={},pre=[],mid=[];
      pool.forEach(function(p){var l=p.v.toLowerCase();if(seen[l]||l===part)return;seen[l]=1;var i=l.indexOf(part);if(i===0)pre.push(p);else if(i>0&&part.length>1)mid.push(p);});
      popItems=pre.concat(mid).slice(0,8);popI=0;
      if(!popItems.length||(!part&&dot<0)){hidePop();return;}
      pop.textContent='';
      popItems.forEach(function(p,i){var r=el('div','sql-pi'+(i===0?' on':''));r.appendChild(el('span',null,p.v));r.appendChild(el('span','sql-n',p.k));
        r.onmousedown=function(ev){ev.preventDefault();popI=i;accept();};pop.appendChild(r);});
      var c=caret();pop.style.left=Math.min(c.left,edw.clientWidth-220)+'px';pop.style.top=c.top+'px';pop.hidden=false;
    }
    function accept(){
      var p=popItems[popI];if(!p)return;var s=ed.selectionStart,before=ed.value.slice(0,s),m=/[\w$]*$/.exec(before),n=m?m[0].length:0;
      ed.value=before.slice(0,before.length-n)+p.v+ed.value.slice(s);var at=s-n+p.v.length;ed.setSelectionRange(at,at);hidePop();refs();
    }
    function markPop(){for(var i=0;i<pop.children.length;i++)pop.children[i].className='sql-pi'+(i===popI?' on':'');}
    /** Toạ độ con trỏ trong textarea: div gương cùng font/padding/độ rộng, đo vị trí một span đặt ở caret. */
    function caret(){
      var cs=getComputedStyle(ed),d=el('div'),props=['fontFamily','fontSize','lineHeight','padding','border','boxSizing','letterSpacing','wordSpacing','tabSize'];
      props.forEach(function(k){d.style[k]=cs[k];});
      d.style.position='absolute';d.style.visibility='hidden';d.style.whiteSpace='pre-wrap';d.style.wordWrap='break-word';d.style.width=ed.clientWidth+'px';
      d.textContent=ed.value.slice(0,ed.selectionStart);var sp=el('span',null,'​');d.appendChild(sp);edw.appendChild(d);
      var r={left:sp.offsetLeft,top:sp.offsetTop+sp.offsetHeight-ed.scrollTop+2};edw.removeChild(d);return r;
    }
    function runIt(){
      hidePop();var q=ed.value.trim();if(!q)return;var env=envSel.value,seq=++sqlSeq,t0=Date.now();
      pref.last=q;sqlSave(pref);stat.className='sql-stat';stat.textContent='Running on '+env+'…';res.textContent='';
      var tick=setInterval(function(){if(seq===sqlSeq)stat.textContent='Running on '+env+'… '+Math.round((Date.now()-t0)/1000)+'s';},1000);
      sqlQuery(env,q).then(function(r){
        clearInterval(tick);if(seq!==sqlSeq||!sqlPane)return;
        if(!r.ok){stat.className='sql-stat err';stat.textContent=r.error;return;}
        stat.textContent=r.total+' row'+(r.total===1?'':'s')+' · '+(r.ms/1000).toFixed(1)+'s · '+env+(r.rows.length<r.total?' · showing first '+r.rows.length:'');
        if(r.truncated){stat.className='sql-stat err';stat.textContent+=' · ⚠ output cut by the server — add a LIMIT';}
        var tb=el('table','sql-grid'),hr=el('tr');r.cols.forEach(function(c){hr.appendChild(el('th',null,c));});
        var th=el('thead');th.appendChild(hr);tb.appendChild(th);var bd=el('tbody');
        r.rows.forEach(function(row){var tr=el('tr');row.forEach(function(v){var td=el('td',v==='NULL'?'null':null,v);td.title=v;tr.appendChild(td);});bd.appendChild(tr);});
        tb.appendChild(bd);res.appendChild(tb);});
    }
    run.onclick=runIt;
    ed.oninput=complete;ed.onblur=function(){setTimeout(hidePop,100);};ed.onscroll=hidePop;
    ed.onkeydown=function(ev){
      if(ev.key==='Enter'&&(ev.metaKey||ev.ctrlKey)){ev.preventDefault();runIt();return;}
      if(pop.hidden)return;
      if(ev.key==='ArrowDown'||ev.key==='ArrowUp'){ev.preventDefault();popI=(popI+(ev.key==='ArrowDown'?1:popItems.length-1))%popItems.length;markPop();}
      else if(ev.key==='Tab'||ev.key==='Enter'){ev.preventDefault();accept();}
      else if(ev.key==='Escape'){ev.preventDefault();ev.stopPropagation();hidePop();}
      else if(ev.key==='ArrowLeft'||ev.key==='ArrowRight')hidePop();
    };
    envSel.onchange=loadDbs;dbSel.onchange=loadTables;
    P.onkeydown=function(ev){if(ev.key==='Escape'){ev.stopPropagation();closeSql();}};
    loadDbs();refs();if(isDesk())ed.focus();
  }
  /** Mã tính ở host (secret không bao giờ xuống trình duyệt). Sheet tự mở lại khi mã sớm nhất hết hạn — nếu nó vẫn đang mở. */
  var totpTimer=null;
  function pickTotp(note){
    clearTimeout(totpTimer);
    fetch('/api/totp').then(function(r){return r.json();}).then(function(d){
      var es=d.entries||[],at=Date.now();
      var items=es.map(function(e){var c=e.code,h=Math.ceil(c.length/2);return {label:e.name,description:c.slice(0,h)+' '+c.slice(h)+' \u00B7 '+e.left+'s',e:e};});
      items.push({label:'+ Add\u2026',value:'add'});if(es.length)items.push({label:'Remove\u2026',value:'remove'});
      openSheet('2FA',items,function(it){
        clearTimeout(totpTimer);
        if(it.value==='add'){openInput('Paste otpauth:// link or base32 secret','','otpauth://totp/\u2026',function(raw){if(!raw.trim())return;
          openInput('Name','','e.g. Duy T\u00E2n VPN',function(name){POST({type:'totpAdd',uri:raw,name:name});});});return;}
        if(it.value==='remove'){openSheet('Remove which?',es.map(function(e){return {label:e.name,e:e};}),function(r){
          openSheet('Remove "'+r.e.name+'"? Its secret is deleted.',[{label:'Remove',value:'yes'},{label:'Cancel',value:'no'}],function(k){if(k.value==='yes')POST({type:'totpRemove',index:r.e.index,name:r.e.name});});});return;}
        // Còn ≤3 s thì copy mã kế tiếp: dán sau 1–2 s vẫn còn hiệu lực.
        var left=it.e.left-Math.floor((Date.now()-at)/1000);copyText('Code',left<=3?it.e.next:it.e.code);pickTotp('\u2713 '+it.e.name+' copied');
      },false,note||(es.length?'Tap to copy.':''));
      if(es.length){var min=Math.min.apply(null,es.map(function(e){return e.left;}));
        totpTimer=setTimeout(function(){var h=sheet&&!sheet.hidden&&sheet.querySelector('.sheet-head');if(h&&h.firstChild&&h.firstChild.nodeValue==='2FA')pickTotp();},min*1000+150);}
    }).catch(function(){inbound({type:'error',message:'Could not read 2FA codes.'});});
  }
  /** Nhảy sang session đang chạy kế tiếp/trước đó (vòng). */
  function cycleRunning(dir){
    state().then(function(s){
      var run=s.sessions.filter(function(x){return x.status==='running';}); if(!run.length)return;
      var keys=run.map(function(x){return x.provider+'|'+x.nativeSessionId;}),i=keys.indexOf(curSid);
      var next=keys[(i<0?(dir>0?0:keys.length-1):(i+dir+keys.length)%keys.length)];
      if(next!==curSid)openPicked({value:next});
    });
  }
  function b64path(p){return encodeURIComponent(btoa(unescape(encodeURIComponent(p))).replace(/\+/g,'-').replace(/\//g,'_').replace(/=+$/,''));}
  /** File chữ mở trong sheet chỉ đọc từ `/api/text` (chỉ file trong project), cả desktop: app mặc định của
   *  .rs/.swift/.m là Xcode — bấm một đường dẫn mà bật cả Xcode. Desktop thì cái `/api/text` không chịu (ngoài project,
   *  file nhị phân, PDF…) và ảnh mới ra app ngoài qua `window.open('/api/file?p=')` (window.rs). `x.rs:12[:3]` ⇒ dòng 12. */
  function openPath(p){
    var m=/^(.*?):(\d+)(?::\d+)?$/.exec(p),file=m?m[1]:p,line=m?+m[2]:0,desk=!!(window.ipc&&window.ipc.postMessage);
    var ext=function(){window.open('/api/file?p='+b64path(file),'_blank');};
    if(IMG.test(file)){ext();return;}
    fetch('/api/text?p='+b64path(file)).then(function(r){return r.ok?r.json():r.text().then(function(t){throw new Error(t||('HTTP '+r.status));});})
      .then(function(d){showText(d,line,desk?ext:null);},function(e){if(desk)ext();else inbound({type:'error',message:'Cannot show '+file+': '+e.message});});
  }
  /** Mỗi dòng một khối có số dòng (CSS ::before): nhảy tới `:N` không phải đoán chiều cao dòng. Quá TEXT_LINES
   *  dòng thì phần sau là một khối chữ trần — 30k node trên iPhone cũ là khựng thấy rõ. */
  var TEXT_LINES=20000;
  function showText(d,line,ext){
    var s=document.getElementById('sheet'); if(!s)return;
    s.textContent=''; s.hidden=false; sheet=s;
    var box=document.createElement('div'); box.className='sheet-box text-view';
    var head=document.createElement('div'); head.className='sheet-head';
    var t=document.createElement('span'); t.className='text-title'; t.textContent=d.title||(d.path.split('/').pop()+(d.truncated?' · first 1 MB':'')); t.title=d.path; head.appendChild(t);
    if(ext){var o=document.createElement('button'); o.className='sheet-x'; o.textContent='\u2197'; o.title='Open in default app'; o.onclick=function(){closeSheet();ext();}; head.appendChild(o);}
    var x=document.createElement('button'); x.className='sheet-x'; x.textContent='✕'; x.onclick=closeSheet; head.appendChild(x); box.appendChild(head);
    var pre=document.createElement('pre'); pre.className='text-body';
    var lines=d.text.split('\n'),n=Math.min(lines.length,TEXT_LINES),target=null;
    for(var i=0;i<n;i++){var ln=document.createElement('span');ln.className=i+1===line?'text-line hit':'text-line';ln.setAttribute('data-n',String(i+1));ln.textContent=lines[i];pre.appendChild(ln);if(i+1===line)target=ln;}
    if(lines.length>n)pre.appendChild(document.createTextNode(lines.slice(n).join('\n')));
    box.appendChild(pre); s.appendChild(box);
    s.onclick=function(ev){if(ev.target===s)closeSheet();};
    if(target)setTimeout(function(){pre.scrollTop=Math.max(0,target.offsetTop-pre.clientHeight/3);},0);
  }

  // Message do bridge tự xử; phần còn lại đi thẳng ra server.
  /**
   * Chip git bấm được trên desktop thì mở file; ở đây mở file là chuyện không có thật
   * (xem `openPath`), nên sheet này CHỈ để đọc — danh sách file kèm +/-, chạm thì đóng lại.
   */
  function pickChanged(){
    var cs=(lastScm&&lastScm.changes)||[];
    openSheet('Changed files',cs.map(function(c){
      return {label:c.path,description:c.untracked?'untracked':'+'+c.added+' \u2212'+c.removed};
    }),function(){});
  }
  /**
   * Clipboard phải là của MÁY ĐANG XEM. Đẩy qua host thì ID rơi vào clipboard của máy chạy
   * VS Code, còn cái điện thoại đang cầm thì không có gì.
   */
  function copySessionId(){
    var id=(curSid||'').split('|')[1]||'';
    if(!id){inbound({type:'error',message:'No session yet.'});return;}
    // Không có toast trong chat.js; đổi nhãn chính nút vừa bấm là phản hồi rẻ nhất mà thấy được.
    var btn=document.getElementById('copyid');
    var ok=function(){if(!btn)return;btn.textContent='\u2713';setTimeout(function(){btn.textContent='ID';},1200);};
    try{
      // navigator.clipboard chỉ có trên secure context; LAN thì là http trần, nên phải có đường lùi.
      if(navigator.clipboard&&navigator.clipboard.writeText)
        navigator.clipboard.writeText(id).then(ok,function(){prompt('Session ID',id);});
      else prompt('Session ID',id);
    }catch(e){prompt('Session ID',id);}
  }
  var LOCAL={pickProvider:pickProvider,pickProject:pickProject,pickHistory:pickHistory,pickModel:function(){pickOption('model');},
             pickEffort:function(){pickOption('effort');},pickSlash:pickSlash,pickChanged:pickChanged,copySessionId:copySessionId};

  window.acquireVsCodeApi=function(){
    return {
      postMessage:function(msg){
        if(!msg||typeof msg!=='object')return;
        if(LOCAL[msg.type]){LOCAL[msg.type]();return;}
        // href đến từ markdown do agent sinh ra: chỉ http(s), y như host lọc ở webviewProtocol.
        if(msg.type==='openLink'){
          // Cửa sổ desktop: server mở hộ để chọn đúng Chrome profile của project (hub.rs openLink).
          if(/^https?:\/\//i.test(String(msg.href||''))){if(/DevHubDesk/.test(navigator.userAgent))POST({type:'openLink',href:msg.href});else window.open(msg.href,'_blank','noopener');}
          else inbound({type:'error',message:'Refused to open a non-http link: '+String(msg.href||'').slice(0,200)});
          return;
        }
        if(msg.type==='openFile'){openPath(msg.path);return;}
        POST(msg);
      },
      // `chat.js` dùng chỗ này để giữ nháp qua lần reload; localStorage là bản mobile của nó.
      getState:function(){try{return JSON.parse(localStorage.getItem('devhub.mobile.state')||'null');}catch(e){return null;}},
      setState:function(v){try{localStorage.setItem('devhub.mobile.state',JSON.stringify(v));}catch(e){}}
    };
  };
  // `?vv=1`: iPhone ở đây không cắm Web Inspector được, nên in số đo thẳng lên màn hình. Đây là
  // thứ duy nhất phân biệt được "hụt canvas" với "bị pan" — hai cái nhìn bằng mắt giống hệt nhau.
  // `window.location` chứ không phải `location` trần: bridge chạy trong test với đúng bộ global
  // được truyền vào (mobileServer.test.ts), ở đó không có biến toàn cục `location`.
  if(/[?&]vv=1/.test((window.location||{}).search||'')){
    var vvBox=document.createElement('div');vvBox.id='vvdebug';document.body.appendChild(vvBox);
    var vvDraw=function(){
      var v=window.visualViewport||{},f=document.querySelector('footer'),
          r=f&&f.getBoundingClientRect?f.getBoundingClientRect():null;
      vvBox.textContent='inner '+window.innerHeight+'  vv '+Math.round(v.height||0)
        +'  offTop '+Math.round(v.offsetTop||0)
        +'\nscrollY '+Math.round(window.scrollY||0)+'  kb '+(document.body.dataset.keyboard||'-')
        +'\nbody '+Math.round(document.body.getBoundingClientRect().height)
        +'  footer.bottom '+(r?Math.round(r.bottom):'?')
        +'\nđáy nhìn thấy '+Math.round((v.offsetTop||0)+(v.height||0));
    };
    if(window.visualViewport){window.visualViewport.addEventListener('resize',vvDraw);
      window.visualViewport.addEventListener('scroll',vvDraw);}
    document.addEventListener('focusin',function(){setTimeout(vvDraw,250);});
    document.addEventListener('focusout',function(){setTimeout(vvDraw,250);});
    setInterval(vvDraw,500);vvDraw();
  }
  // `chat.css` đẩy contrast của chữ đậm qua class theme mà workbench gắn lên body; ở đây
  // không có ai gắn, nên `--strong` sẽ kẹt ở giá trị mặc định.
  try{document.body.classList.add(window.matchMedia('(prefers-color-scheme: dark)').matches?'vscode-dark':'vscode-light');}catch(e){}
  // Trên điện thoại Enter là xuống dòng như ChatGPT. `chat.js` được nạp sau bridge và gắn
  // handler bubble Enter-to-send lên textarea; capture listener này chặn handler đó nhưng KHÔNG
  // preventDefault, nên WebKit vẫn tự chèn newline. Gửi chỉ còn nút ↑.
  // Chỉ màn cảm ứng: có chuột (cửa sổ desktop, trình duyệt laptop) thì Enter gửi, ⇧Enter xuống dòng.
  document.addEventListener('keydown',function(e){
    if(!isDesk()&&e.key==='Enter'&&e.target&&e.target.id==='input')e.stopImmediatePropagation();
  },true);
  if(isDesk()){document.documentElement.classList.add('desk');document.body.classList.add('desk');}
  // Cửa sổ app: thanh tiêu đề trong suốt (window.rs) ⇒ trang tự làm vùng kéo. Chỉ chỗ trống của các thanh trên cùng;
  // bấm đúp = zoom như thanh tiêu đề thật. Windows giữ thanh tiêu đề thật ⇒ không chừa chỗ nút đèn, không tự kéo.
  if(isDesk()&&window.ipc&&window.ipc.postMessage&&!/Windows NT/.test(navigator.userAgent)){
    document.documentElement.classList.add('ntb');
    document.addEventListener('mousedown',function(e){
      var t=e.target; if(e.button!==0||!t||!t.closest)return;
      if(!t.closest('header,#tabs,body.docked .drawer-box .sheet-head')||t.closest('button,input,textarea,select,a,.tab'))return;
      e.preventDefault(); window.ipc.postMessage(e.detail===2?'zoom':'drag');
    });
  }
  // Cửa sổ app trên Windows không có menu bar (window.rs) ⇒ trang gửi Ctrl+Q (thoát, hỏi nếu còn chat chạy) / Ctrl+Shift+I.
  if(isDesk()&&window.ipc&&window.ipc.postMessage&&/Windows NT/.test(navigator.userAgent)){
    document.addEventListener('keydown',function(e){
      if(!e.ctrlKey||e.altKey||e.metaKey)return;
      var k=(e.key||'').toLowerCase();
      if(k==='q'&&!e.shiftKey){e.preventDefault();window.ipc.postMessage('quit');}
      else if(k==='i'&&e.shiftKey){e.preventDefault();window.ipc.postMessage('devtools');}
    },true);
  }
  (function(){
    var left=document.querySelector('header .left');if(!left)return;
    var b=document.createElement('button');b.id='dock';b.className='chip ghost';b.textContent='\u2630';b.title='Toggle sidebar (\u2318B)';
    b.onclick=toggleDock;left.insertBefore(b,left.firstChild);
  })();
  document.addEventListener('keydown',function(e){
    if((e.metaKey||e.ctrlKey)&&!e.shiftKey&&!e.altKey&&(e.key==='b'||e.key==='B')){e.preventDefault();toggleDock();}
  });
  // Cửa sổ app gọi khi người dùng bấm thông báo (window.rs). Key lạ thì host tự trả lỗi "gone".
  // macOS: WKWebView bật tự sửa chính tả trên textarea ⇒ nó sửa đè chữ mà GoTiengViet/Telex vừa ghép
  // (lúc được lúc không). Chỉ tắt khi có chuột; trên điện thoại autocorrect là của bàn phím, giữ nguyên.
  if(isDesk()){var ta=document.getElementById('input');if(ta){ta.setAttribute('spellcheck','false');ta.setAttribute('autocorrect','off');ta.setAttribute('autocomplete','off');ta.setAttribute('autocapitalize','off');}}
  window.devhubOpen=function(k){if(typeof k==='string'&&k.indexOf('|')>0)openPicked({value:k});};
  // ⌘Q khi còn chat chạy: cửa sổ hỏi ở đây, trả lời qua window.ipc (chỉ cửa sổ desktop có).
  window.devhubConfirmQuit=function(n){
    openSheet('Quit Dev Hub? '+n+' chat'+(n>1?'s are':' is')+' still running',[{label:'Quit anyway',description:'stops the running '+(n>1?'turns':'turn')+'; history stays',value:'quit'},{label:'Cancel',value:'no'}],
      function(it){if(it.value==='quit'&&window.ipc&&window.ipc.postMessage)window.ipc.postMessage('quit-now');});
  };
  window.addEventListener('resize',applyDock);
  renderTabs();
  applyDock();
  document.addEventListener('keydown',function(e){if(e.key!=='Escape')return;if(sheet)closeSheet();else if(quotaPane)closeQuota();else if(dOpen)settle(false);});
  // ⌘] / ⌘[ (Ctrl ngoài Mac): tab kế / trước. Thêm ⇧: session đang chạy kế / trước.
  document.addEventListener('keydown',function(e){
    if(!(e.metaKey||e.ctrlKey)||e.altKey)return;
    if(!e.shiftKey){if(isDesk()&&(e.code==='BracketRight'||e.code==='BracketLeft')){e.preventDefault();tabStep(e.code==='BracketRight'?1:-1);}return;}
    if(e.code==='BracketRight'){e.preventDefault();cycleRunning(1);} else if(e.code==='BracketLeft'){e.preventDefault();cycleRunning(-1);}
  });
  connect();
})();
