/* Host-only presentation adapter for the original RC8 static HTML.
 * No RC8 runtime scripts, platform commands or network transport.
 * Typed JSON binds the portable Rust host backend and its local archive actions.
 */
'use strict';
const $=id=>document.getElementById(id);
const token=document.querySelector('meta[name="host-session"]').content;
const views={library:'BANANA DRIVE',drive:'NETWORK SETTINGS',advanced:'ADVANCED SETTINGS',modules:'RUNTIME MODULES',system:'SYSTEM & DIAGNOSTICS',about:'ABOUT & CREDITS'};
let items=[],selected=null,profiles=new Map(),busy=false,latestOperation='No operations yet.',statusSnapshot=null;
let observedMode=null,iconObserver=null,iconQueue=[],iconRunning=false;
let networkConfig={enabled:false,host:'',port:18773,root:'',scan_depth:5,timeout_sec:10,reconnect:true,workers:4,ram_mib:128,prefetch:true,cache_limit_mib:1024,debug:false,logging:false},networkItems=[];
const iconCache=new Map(),preferredSources=new Map();
const number=v=>Number(v).toLocaleString();
function operation(v){latestOperation=v;text('latest-operation',v)}
function addDetail(t,k,v){const r=node('div','detail-line');r.append(node('span','',k),node('strong','',v));t.append(r);}
function renderDatasetStatus(target,s){
    target.replaceChildren();
    for(const [k,v] of [['Verified reads',number(s.verified_reads)],['Rejected reads',number(s.rejected_reads)],
        ['Verified bytes',number(s.delivered_bytes)],['Last successful read',s.verified_reads?(s.last_read_us/1000).toFixed(3)+' ms':'Not measured']])addDetail(target,k,v);
}
async function refreshDatasetStatus(id,target){
    try{const s=await api('dataset-status',{id});if(target.isConnected&&selected?.id===id)renderDatasetStatus(target,s);}
    catch(e){if(target.isConnected)target.textContent='Dataset status unavailable: '+String(e);}
}
function node(tag,cls,txt){const n=document.createElement(tag);if(cls)n.className=cls;if(txt!==undefined)n.textContent=String(txt);return n;}
function text(id,v){const e=$(id);if(e)e.textContent=v}
function button(label,fn,cls='btn secondary'){const b=node('button',cls,label);b.type='button';b.addEventListener('click',fn);return b}
function svg(symbol){const s=document.createElementNS('http://www.w3.org/2000/svg','svg');const u=document.createElementNS(s.namespaceURI,'use');u.setAttribute('href','#'+symbol);s.append(u);return s}
function message(v,error=false){text('toast',v);$('toast').className='toast show '+(error?'error':'success')}
async function api(action,fields={}){
    const r=await fetch('/api',{method:'POST',headers:{'Content-Type':'application/json','X-Session':token},body:JSON.stringify({action,...fields})});
    const j=await r.json();if(!r.ok||!j.ok)throw Error(j.error||'request failed');return j.result;
}
async function run(fn){if(busy)return;busy=true;try{await fn()}catch(e){message(String(e),true)}finally{busy=false}}
function openView(v){
    if(!Object.hasOwn(views,v))return;
    document.querySelectorAll('.view').forEach(e=>e.classList.toggle('active',e.id==='view-'+v));
    for(const el of document.querySelectorAll('[data-view]')){if(el.closest('.nav'))el.setAttribute('aria-current',el.getAttribute('data-view')===v?'page':'false');}
    text('breadcrumb',views[v]);
    // Returning to the library must not close/reprepare an existing read session.
    if(v==='library')renderLibrary();
    if(v==='system'||v==='modules'||v==='advanced')run(refreshStatus);
    if(v==='drive')paintNetworkCatalogue();
    window.scrollTo(0,0);
}
// Ordinary host read preferences, deliberately separate from platform profiles.
// Include the fixture identity and size so a stale numeric selection cannot
// silently apply preferences from another dataset.
function profileKey(item){
    return 'monkey.host.read.v1:'+JSON.stringify([item.id,item.name,item.size]);
}
function validRange(p,size){
    return p!==null&&typeof p==='object'&&Number.isSafeInteger(p.offset)&&
        Number.isSafeInteger(p.length)&&p.offset>=0&&p.length>=0&&
        p.length<=1048576&&p.offset<=size&&p.length<=size-p.offset;
}
function defaultProfile(size){
    const offset=Math.min(size,262120);
    return {offset,length:Math.min(size-offset,262200)};
}
function profile(){
    const item=selected,key=profileKey(item);
    if(!profiles.has(key)){
        let stored=null;
        try{stored=JSON.parse(localStorage.getItem(key));}catch(_){}
        profiles.set(key,validRange(stored,item.size)?
            {offset:stored.offset,length:stored.length}:defaultProfile(item.size));
    }
    return profiles.get(key);
}
function saveReadProfile(item,p){
    if(!validRange(p,item.size))throw Error('Invalid read range');
    const key=profileKey(item);
    profiles.set(key,{offset:p.offset,length:p.length});
    try{
        localStorage.setItem(key,JSON.stringify(p));
        return true;
    }catch(_){return false;}
}
function numeric(label,val,min,max){const wrap=node('div','setting-field');const l=node('label','',label);const field=node('input');field.type='number';field.min=min;field.max=max;field.value=val;l.append(field);wrap.append(l);return [wrap,field]}
function openProfile(){
    if(!selected||selected.source!=='local_fixture')return;
    const item=selected;
    openDialog(item.name,'GAME-SPECIFIC SETTINGS · HOST LAB');
    const target=$('dialog-content');
    const size=item.size;
    const p=profile();const grid=node('div','setting-grid');
    const [a,offset]=numeric('Default read offset (bytes)',p.offset,0,selected.size);
    const [b,length]=numeric('Default read length (bytes)',p.length,0,1048576);
    grid.append(a,b);target.append(grid);
    const save=button('Save host read preferences',()=>{
        if(offset.value===''||length.value===''){message('Invalid range',true);return;}
        const p={offset:Number(offset.value),length:Number(length.value)};
        if(!validRange(p,size)){message('Invalid range',true);return;}
        const persisted=saveReadProfile(item,p);
        closeProfile();renderDetails();
        message(persisted?'Host preferences saved in this browser':'Host preferences saved for this session only');
    },'btn primary');
    target.append(node('p','detail-muted','Host read preferences apply to this generated dataset only and are retained in this browser when storage is available.'),save);
    target.append(node('p','detail-muted','Platform-specific settings are unavailable in this build. Archive engine settings are managed in the selected archive profile.'));
}
function openDialog(title,caption){$('dialog-title').textContent=title;$('dialog-caption').textContent=caption;$('dialog-content').replaceChildren();$('dialog-layer').classList.add('open');$('dialog-layer').setAttribute('aria-hidden','false');$('dialog-close').focus();}
function closeDialog(){$('dialog-layer').classList.remove('open');$('dialog-layer').setAttribute('aria-hidden','true');}
function closeProfile(){closeDialog()}
function groupKey(item){
    return typeof item.title_id==='string'&&/^(PPSA|CUSA)[0-9]{5}$/.test(item.title_id)?'title:'+item.title_id:'source:'+item.id;
}
function groupLibrary(sources){
    const groups=new Map();
    for(const item of sources){
        const id=groupKey(item);
        if(!groups.has(id))groups.set(id,{id,title_id:id.startsWith('title:')?item.title_id:null,sources:[]});
        groups.get(id).sources.push(item);
    }
    for(const g of groups.values()){
        g.name=g.sources.find(x=>x.title_name)?.title_name||g.sources[0].title||g.sources[0].name.split('/').pop();
    }
    return [...groups.values()].sort((a,b)=>a.name.localeCompare(b.name,undefined,{numeric:true})||a.id.localeCompare(b.id));
}
function sourceLabel(item){
    return ({ssd:'Internal SSD',usb:'USB storage',local:'Local storage',network:'Banana Network'})[item.location]||
        (item.source==='local_fixture'?'Generated data':'Local storage');
}
function sourceMatches(item,filter){
    if(filter==='all')return true;
    if(filter==='local')return item.location!=='network';
    if(filter==='network')return item.location==='network';
    if(filter==='ssd'||filter==='usb')return item.location===filter;
    if(filter==='pkg'||filter==='debug_pkg')return ['pkg','fpkg'].includes(item.format);
    if(filter==='folder')return item.source==='local_folder';
    if(filter==='other')return !item.format;
    return item.format===filter;
}
function visibleGroups(sources,filter,query){
    return groupLibrary(sources).map(g=>({...g,matching:g.sources.filter(x=>sourceMatches(x,filter))}))
        .filter(g=>g.matching.length&&(g.name+' '+(g.title_id||'')+' '+g.sources.map(x=>[x.name,x.title,x.title_id,x.content_id].filter(Boolean).join(' ')).join(' ')).toLowerCase().includes(query));
}
function preferredKey(group){return 'monkey.host.source.v1:'+group.id;}
function preferredSource(group){
    const key=preferredKey(group);
    if(!preferredSources.has(key)){
        try{preferredSources.set(key,localStorage.getItem(key));}catch(_){}
    }
    return preferredSources.get(key)||null;
}
function rememberSource(item){
    const group={id:groupKey(item)},key=preferredKey(group);
    preferredSources.set(key,item.id);
    try{localStorage.setItem(key,String(item.id));}catch(_){}
}
function chooseFrom(group){
    const eligible=group.matching||group.sources;
    return eligible.find(x=>x.id===selected?.id)||eligible.find(x=>String(x.id)===String(preferredSource(group)))||eligible[0];
}
function chooseLibrarySource(item,remember=true){
    if(selected?.id!==item.id)observedMode=null;
    selected=item;
    if(remember)rememberSource(item);
}
const engineProfileDefaults={automatic:true,reconnect:true,dual_ram:true,learning:true,assistance:false,local_baseline:false,server_assistance:false};
const engineProfiles=new Map();
function engineProfileKey(item){return 'monkey.host.engine.v1:'+groupKey(item);}
function engineProfile(item){
    const key=engineProfileKey(item);
    if(!engineProfiles.has(key)){
        let stored=null;
        try{stored=JSON.parse(localStorage.getItem(key));}catch(_){}
        const p={...engineProfileDefaults};
        for(const k of Object.keys(p))if(typeof stored?.[k]==='boolean')p[k]=stored[k];
        engineProfiles.set(key,p);
    }
    return {...engineProfiles.get(key)};
}
function saveEngineProfile(item,p){
    const key=engineProfileKey(item);engineProfiles.set(key,{...p});
    try{localStorage.setItem(key,JSON.stringify(p));return true;}catch(_){return false;}
}
async function loadSystemProfile(item){
    if(!/^title:/.test(groupKey(item)))return 'unavailable';
    const result=await api('title-profile-get',{title_id:item.title_id});
    if(result.state==='saved'){
        const p={...engineProfileDefaults};
        for(const k of Object.keys(p)){
            if(typeof result.profile?.[k]!=='boolean')throw Error('Invalid saved engine profile');
            p[k]=result.profile[k];
        }
        engineProfiles.set(engineProfileKey(item),p);
    }
    return result.state;
}
async function applyArchiveProfile(item,group){
    await loadSystemProfile(item);
    const profile=engineProfile(item);
    const {server_assistance,...base}=profile;
    await api('archive-profile',base);
    const status=await api('archive-advice-config',{enabled:server_assistance});profile.server_assistance=status.enabled;
    if(!profile.automatic)return profile;
    const siblings=group.sources.filter(s=>s.id!==item.id&&s.format===item.format&&
        s.name.split('/').pop()===item.name.split('/').pop()&&['local_archive','network_archive'].includes(s.source)).slice(0,15);
    for(const s of siblings){
        await api(s.source==='local_archive'?'archive-candidate-local':'network-candidate',{generation:s.generation,ordinal:s.ordinal});
    }
    return profile;
}
function engineProfilePanel(item,{reopen=true,requireDisk=false}={}){
    const p=engineProfile(item),panel=node('div','details-table'),fields={};
    panel.append(node('h3','','Game-specific engine settings'));
    for(const [key,label] of [['automatic','Automatic replica matching'],['reconnect','Automatic verification / reconnect'],
        ['dual_ram','Dual RAM'],['learning','Learning'],['assistance','Allow manual SSD assistance'],
        ['server_assistance','Server-guided SSD assistance (confirmed BNP2 mirror server)'],
        ['local_baseline','Use selected archive as byte comparison reference']]){
        const row=node('label','detail-line'),field=node('input');field.type='checkbox';field.checked=p[key];fields[key]=field;
        row.append(node('span','',label),field);panel.append(row);
    }
    panel.append(node('p','hint','Selected-source baseline reads whole referenced volumes. It establishes replica equality, not authenticity. Independent configured digests take precedence.'));
    panel.append(button('Save game engine settings',()=>run(async()=>{
        const next=Object.fromEntries(Object.entries(fields).map(([k,v])=>[k,v.checked]));
        const state=await loadSystemProfile(item);
        if(requireDisk&&state==='unavailable')throw Error('Configure a private profile directory to save title settings.');
        if(state!=='unavailable'){
            await api('title-profile-set',{title_id:item.title_id,...next});
        }
        const saved=saveEngineProfile(item,next);
        if(reopen)await renderDetails();
        message(state!=='unavailable'?(reopen?'Game engine settings saved on disk':'Title profile saved on disk; applied on next archive open'):saved?'Settings saved in this browser':'Settings saved for this session');
    }),'btn primary'));
    return panel;
}
function artworkSource(group){
    return group.sources.find(x=>['local_archive','local_folder'].includes(x.source));
}
function enqueueIcon(target,item){
    if(!item||!target.isConnected)return;
    const key=item.generation+':'+item.id;
    function paint(image){
        if(!image||!target.isConnected||target.querySelector('.rc3-game-icon'))return;
        const img=node('img','rc3-game-icon');img.alt='';img.decoding='async';img.onerror=()=>img.remove();img.src=image;target.append(img);
    }
    if(iconCache.has(key)){paint(iconCache.get(key));return;}
    iconQueue.push({target,item,key,paint});
    if(!iconRunning)void drainIcons();
}
async function drainIcons(){
    iconRunning=true;
    try{
        while(iconQueue.length){
            const task=iconQueue.shift();
            if(!task.target.isConnected)continue;
            try{
                if(!iconCache.has(task.key)){
                    const item=task.item;
                    const r=await api('title-icon',{kind:item.source==='local_folder'?'folder':'archive',generation:item.generation,ordinal:item.ordinal});
                    const image=typeof r.image==='string'&&r.image.startsWith('data:image/png;base64,')?r.image:null;
                    if(iconCache.size>=32)iconCache.delete(iconCache.keys().next().value);
                    iconCache.set(task.key,image);
                }
                task.paint(iconCache.get(task.key));
            }catch(_){}
        }
    }finally{iconRunning=false;}
}
function observeIcon(target,item){
    if(!item)return;
    if(typeof IntersectionObserver==='undefined'){return;}
    if(!iconObserver)iconObserver=new IntersectionObserver(entries=>{
        for(const entry of entries){
            if(!entry.isIntersecting)continue;
            iconObserver.unobserve(entry.target);
            enqueueIcon(entry.target,entry.target.monkeyIconSource);
        }
    });
    target.monkeyIconSource=item;iconObserver.observe(target);
}
function sourceChoices(group){
    const panel=node('div','rc3-source-group');
    panel.append(node('h3','','Library sources'),node('p','detail-muted','Selected source for inspection and reading. This is not a Home registration.'));
    for(const item of group.sources){
        const label=node('label','rc3-source'),radio=node('input');radio.type='radio';radio.name='monkey-library-source';radio.checked=item.id===selected?.id;
        radio.addEventListener('change',()=>run(async()=>{
            chooseLibrarySource(item);renderLibrary();await renderDetails();
        }));
        const desc=node('span');desc.append(node('b','',sourceLabel(item)+' · '+(item.format||'Unknown').toUpperCase()),node('small','',item.name));
        if(item.version)desc.append(node('small','','Version '+item.version));
        label.append(radio,desc);panel.append(label);
    }
    return panel;
}
function playgoPreferenceLabel(result){
    if(typeof result?.enabled!=='boolean'||typeof result?.storage_available!=='boolean'||result.applied!==false)
        throw Error('Invalid PlayGo preference response');
    return (result.enabled?'ON':'OFF')+' · '+(result.storage_available?'saved preference':'storage unavailable')+' · not applied to console';
}
function playgoPreferencePanel(item){
    const panel=node('div','details-table'),status=node('p','hint','Loading PlayGo preference…');
    panel.append(node('h3','','PlayGo preference'));
    const field=node('input');field.type='checkbox';field.checked=true;field.disabled=true;
    const row=node('label','detail-line');row.append(node('span','','PlayGo (default ON)'),field);
    const save=button('Save PlayGo preference',()=>run(async()=>{
        save.disabled=true;field.disabled=true;
        try{
            const r=await api('title-playgo-set',{title_id:item.title_id,enabled:field.checked});
            status.textContent=playgoPreferenceLabel(r);field.checked=r.enabled;
            field.disabled=!r.storage_available;
        }catch(e){
            status.textContent='Save not confirmed: '+String(e);
            // Do not permanently disable a previously available preference
            // after a transient write failure. The user can retry explicitly.
            field.disabled=false;throw e;
        }
        finally{save.disabled=field.disabled;}
    }));
    save.disabled=true;panel.append(row,status,save);
    api('title-playgo-get',{title_id:item.title_id}).then(r=>{
        if(!panel.isConnected)return;
        status.textContent=playgoPreferenceLabel(r);field.checked=r.enabled;
        field.disabled=!r.storage_available;save.disabled=!r.storage_available;
    }).catch(e=>{if(panel.isConnected)status.textContent=String(e);});
    return panel;
}
async function renderDetails(preserveArchive=false){
    if(observedMode){observedMode=null;renderLibrary();}
    const t=$('source-details');t.replaceChildren();const icon=node('div','detail-icon');icon.append(svg('i-disc'));t.append(icon);
    if(!selected){await api('archive-close');t.append(node('h3','detail-title','Pick your banana 🍌'));return}
    const group=groupLibrary(items).find(g=>g.id===groupKey(selected));
    if(!['local_archive','network_archive'].includes(selected.source)){
        observedMode=null;
        await api('archive-close');
    }
    if(group&&['local_archive','local_package','local_folder','network_archive'].includes(selected.source)){
        t.append(node('h3','detail-title',group.name));
        if(group.title_id)t.append(node('p','detail-muted',group.title_id));
        t.append(sourceChoices(group));
        if(typeof group.title_id==='string'&&/^(PPSA|CUSA)[0-9]{5}$/.test(group.title_id))t.append(playgoPreferencePanel({title_id:group.title_id}));
        // The source is selected separately from its title group.
        if(['local_archive','local_folder'].includes(selected.source))enqueueIcon(icon,selected);
    }
    if(selected.source==='network_archive'){
        const item=selected,meta=node('div','details-table'),status=node('div','message-box','Network catalogue entry');
        for(const [k,v] of [['Server',item.endpoint],['Path',item.name],['Format',item.format?.toUpperCase()||'Unknown'],['Index bytes',item.bytes]])addDetail(meta,k,v);
        if(item.version)addDetail(meta,'Version',item.version);
        t.append(meta,status);
        try{
            if(!preserveArchive){
                const opened=await api('network-open',{generation:item.generation,ordinal:item.ordinal});
                if(selected!==item||!meta.isConnected)return;
                if(opened.format!==item.format)throw Error('Network archive changed; refresh library');
            }
            status.textContent='Network archive selected as primary source';
            const profile=preserveArchive?engineProfile(item):await applyArchiveProfile(item,group);
            if(selected!==item||!meta.isConnected)return;
            t.append(engineProfilePanel(item),preparedArchivePanel(item,profile));
        }catch(e){if(selected===item&&meta.isConnected)status.textContent=String(e);}
        return;
    }
    if(selected.source==='local_folder'){
        const item=selected,meta=node('div','details-table'),status=node('div','message-box','Checking folder…');
        addDetail(meta,'Path',item.name);addDetail(meta,'Format','Folder');
        if(item.version)addDetail(meta,'Version',item.version);
        const check=async()=>{
            const r=await api('folder-status',{generation:item.generation,ordinal:item.ordinal});
            if(status.isConnected)status.textContent=r.state==='present'?'Title metadata and entry file present':'Folder unavailable; rescan library';
        };
        t.append(meta,status,button('Refresh folder status',()=>run(check)));
        try{await check();}catch(e){if(status.isConnected)status.textContent=String(e);}
        return;
    }
    if(selected.source==='disk_inventory'){
        t.append(node('h3','detail-title',selected.name),diskInventoryPanel());
        return;
    }
    if(selected.source==='local_copy_set'){
        t.append(node('h3','detail-title',selected.name),copySetPanel());
        return;
    }
    if(selected.source==='local_package'){
        const item=selected;
        const meta=node('div','details-table');
        for(const [k,v] of [['Path',item.name],['File label',item.format.toUpperCase()],
            ['Container',({ps5:'PS5 full',ps4:'PS4',patch:'PS5 patch',unknown:'Unrecognized header'})[item.container]],
            ['Title ID',item.title_id||'Unavailable'],['Content ID',item.content_id||'Unavailable'],['Size',item.bytes+' bytes']])addDetail(meta,k,v);
        t.append(meta);
        const status=node('div','message-box','Checking package header…');
        t.append(status);
        const check=async()=>{
            const r=await api('package-status',{generation:item.generation,ordinal:item.ordinal});
            if(!status.isConnected)return;
            status.textContent=({ 'header-matched':'Header metadata matches catalogue',
                unreadable:'Package header unreadable',changed:'Package changed; rescan library',
                missing:'Package source missing; reconnect or rescan' })[r.state];
        };
        t.append(button('Refresh package status',()=>run(check)));
        const launch=button('Launch game',()=>{},'btn primary');launch.disabled=true;
        t.append(launch,node('p','hint','Console installed-title launch service is not connected in this build. The file label does not establish package signing or installation state.'));
        try{await check();}catch(e){if(status.isConnected)status.textContent=String(e);}
        return;
    }
    if(selected.source==='local_archive'){
        const item=selected;
        const meta=node('div','details-table');
        addDetail(meta,'Index',item.name);
        addDetail(meta,'Source','Local archive catalogue');
        addDetail(meta,'Header format',item.format?item.format.toUpperCase():'Unavailable');
        t.append(meta);
        try{
            if(!preserveArchive){
                const opened=await api('archive-open',{generation:item.generation,ordinal:item.ordinal});
                if(selected!==item||!meta.isConnected)return;
                if(opened.format!==item.format)throw Error('Archive changed; refresh library');
            }
            const profile=preserveArchive?engineProfile(item):await applyArchiveProfile(item,group);
            if(selected!==item||!meta.isConnected)return;
            t.append(engineProfilePanel(item),preparedArchivePanel(item,profile),archivePanel());
        }catch(e){if(selected===item&&meta.isConnected)t.append(node('p','message-box',String(e)));}
        return;
    }
    t.append(node('h3','detail-title',selected.name.split('/').pop()),node('p','detail-muted',selected.name));
    const table=node('div','details-table');for(const [k,v] of [['Source','Local generated data'],['Format','ZSTD'],['Size',selected.size.toLocaleString()+' bytes']]){const r=node('div','detail-line');r.append(node('span','',k),node('strong','',v));table.append(r)}t.append(table);
    const id=selected.id,size=selected.size,name=selected.name;
    const p=profile();const [a,o]=numeric('Read offset (bytes)',p.offset,0,size);const [b,n]=numeric('Read length (bytes)',p.length,0,1048576);
    t.append(a,b);const result=node('div','message-box','Ready to read');const actions=node('div','action-stack');
    const metrics=node('div','details-table','Reading dataset status…');
    actions.append(button('Read & verify',()=>run(async()=>{
        const offset=Number(o.value),length=Number(n.value);
        if(o.value===''||n.value===''||!validRange({offset,length},size)){
            throw Error('Invalid read range');
        }
        try{
            const data=await api('read',{id,offset,length});
            const msg='PASS · '+number(data.bytes)+' bytes equal to original · '+data.ms.toFixed(3)+' ms';
            result.textContent=msg;result.className='message-box success';operation(name+': '+msg);
        }catch(e){
            result.textContent=String(e);result.className='message-box error';operation(name+': '+String(e));throw e;
        }finally{await refreshDatasetStatus(id,metrics);await refreshStatus();}
    }),'btn primary'),button('Game-specific settings',openProfile));
    t.append(actions,result,metrics,node('p','hint','Generated data only. No mount or installation.'));
    refreshDatasetStatus(id,metrics);
}
function renderLibrary(){
    const grid=$('game-grid');if(iconObserver)iconObserver.disconnect();grid.replaceChildren();
    const q=$('search').value.toLowerCase(),filter=$('format-filter').value;
    const groups=groupLibrary(items),visible=visibleGroups(items,filter,q);
    text('game-count','('+groups.length+')');text('filter-count','Showing '+visible.length+' of '+groups.length+' library entries');
    if(!visible.length)grid.append(node('div','empty',items.length?'No matches':'No titles found. Rescan local storage.'));
    for(const group of visible){
        const item=chooseFrom(group),active=selected&&group.id===groupKey(selected);
        const b=button('',()=>run(async()=>{
            chooseLibrarySource(chooseFrom(group));renderLibrary();await renderDetails();
        }),'game-card'+(active?' selected':''));
        b.setAttribute('aria-pressed',String(!!active));b.setAttribute('aria-label','Select '+group.name);
        const art=node('div','game-art fmt-folder');art.append(node('div','art-grid'),svg('i-folder'));
        art.append(node('span','type-flag',group.sources.length+' source'+(group.sources.length===1?'':'s')));
        const mode=active&&observedMode?.id===selected.id?observedMode.mode:null;
        if(['single','dual','multi','unavailable'].includes(mode)){
            const label=({single:'SINGLE',dual:'DUAL',multi:'MULTISOURCE',unavailable:'UNAVAILABLE'})[mode];
            const tag=node('span','type-flag dual-ready-flag',label);tag.title='Observed mode of selected archive member, not the whole title';art.append(tag);
        }
        const body=node('div','game-body');
        body.append(node('strong','',group.name),node('small','',(group.title_id||item.format?.toUpperCase()||'Library')+' · '+[...new Set(group.sources.map(sourceLabel))].join(' / ')));
        b.append(art,body);grid.append(b);observeIcon(art,artworkSource(group));
    }
}
async function loadLibrary(){
    const catalogue=await api('archive-library');
    const next=catalogue.configured||networkConfig.enabled?[]:await api('library');
    for(let start=0;start<catalogue.count;start+=16){
        const page=await api('archive-library-page',{generation:catalogue.generation,start});
        if(page.generation!==catalogue.generation||page.start!==start||page.total!==catalogue.count||
            page.entries.length!==Math.min(16,catalogue.count-start))throw Error('Archive catalogue changed; rescan');
        for(const entry of page.entries){
            const parts=entry.path.split('/');
            const file=parts.pop();
            const parent=parts.pop();
            next.push({...entry,id:'archive:'+entry.path,name:entry.path,title:entry.title_name||parent||file,
                source:'local_archive',generation:catalogue.generation});
        }
    }
    const folders=await api('folder-library',{generation:catalogue.generation});
    if(folders.generation!==catalogue.generation)throw Error('Folder catalogue changed; rescan');
    for(let start=0;start<folders.count;start+=16){
        const page=await api('folder-page',{generation:catalogue.generation,start});
        if(page.generation!==catalogue.generation||page.start!==start||page.total!==folders.count||
            page.entries.length!==Math.min(16,folders.count-start))throw Error('Folder catalogue changed; rescan');
        for(const entry of page.entries){
            next.push({...entry,id:'folder:'+entry.path,name:entry.path,title:entry.title_name||entry.path.split('/').pop(),
                source:'local_folder',generation:catalogue.generation});
        }
    }
    const packages=await api('package-library',{generation:catalogue.generation});
    if(packages.generation!==catalogue.generation)throw Error('Package catalogue changed; rescan');
    for(let start=0;start<packages.count;start+=16){
        const page=await api('package-page',{generation:catalogue.generation,start});
        if(page.generation!==catalogue.generation||page.start!==start||page.total!==packages.count||
            page.entries.length!==Math.min(16,packages.count-start))throw Error('Package catalogue changed; rescan');
        for(const entry of page.entries){
            next.push({...entry,id:'package:'+entry.path,name:entry.path,title:entry.path.split('/').pop(),
                source:'local_package',generation:catalogue.generation});
        }
    }
    const copyInfo=await api('copy-info');
    const inventory=await api('inventory-status');
    if(inventory.state!=='unconfigured'){
        next.unshift({id:'disk-inventory',name:'Persistent host library',format:null,source:'disk_inventory'});
    }
    if(copyInfo.copies){
        next.unshift({id:'local-copy-set',name:'Local file copy set ('+copyInfo.copies+')',
            format:null,source:'local_copy_set',copies:copyInfo.copies});
    }
    const previous=selected;
    items=next.concat(networkItems);observedMode=null;iconCache.clear();
    const groups=groupLibrary(items),oldGroup=previous&&groups.find(g=>g.id===groupKey(previous));
    const firstGroup=oldGroup||groups.find(g=>g.sources.some(x=>['local_archive','local_package','local_folder','network_archive'].includes(x.source)))||groups[0];
    selected=items.find(x=>x.id===previous?.id)||(firstGroup?chooseFrom(firstGroup):null);
    renderLibrary();await renderDetails();
    operation('Library refreshed: '+groups.length+' entries, '+items.length+' sources.');
    await refreshStatus();
}
function diskInventoryPanel(){
    const panel=node('div','detail-section');
    const status=node('div','message-box','Checking SSD inventory…');
    const entry=node('div','details-table');
    const controls=node('div','action-stack');
    const pageSize=16;
    let offset=0,count=0,saved=false,revision=0;
    function navigation(){
        previous.disabled=!saved||offset===0;
        next.disabled=!saved||offset+pageSize>=count;
    }
    async function show(target){
        const ticket=++revision;
        previous.disabled=next.disabled=true;
        try{
            const r=await api('inventory-page',{start:target,limit:pageSize});
            if(ticket!==revision)return;
            if(r.total!==count||r.start!==target||r.entries.length!==Math.min(pageSize,count-target))
                throw Error('Inventory changed; reopen');
            offset=target;
            entry.replaceChildren();
            addDetail(entry,'Entries',count?((offset+1)+'–'+(offset+r.entries.length)+' / '+count):'0');
            for(const item of r.entries)addDetail(entry,item.path,item.bytes===null?'Directory':item.bytes+' bytes');
        }catch(e){
            if(ticket===revision){saved=false;entry.replaceChildren();status.textContent=String(e);}
            throw e;
        }finally{if(ticket===revision)navigation();}
    }
    async function refresh(){
        const ticket=++revision;
        previous.disabled=next.disabled=prepare.disabled=true;
        const r=await api('inventory-status');
        if(ticket!==revision)return;
        count=r.count;offset=0;saved=r.state==='saved';
        status.textContent=saved?'Saved SSD inventory · '+count+' entries':
            r.state==='unsaved'?'Ready to prepare a new inventory':
            r.state==='unconfigured'?'Inventory not configured':'Inventory unavailable';
        prepare.disabled=r.state!=='unsaved';
        entry.replaceChildren();
        if(saved)await show(0);else navigation();
    }
    const prepare=button('Prepare library inventory',()=>run(async()=>{
        await api('inventory-save');operation('Persistent inventory saved.');await refresh();
    }),'btn primary');
    const reopen=button('Reopen saved inventory',()=>run(refresh));
    const previous=button('Previous page',()=>run(async()=>{if(saved&&offset>0)await show(Math.max(0,offset-pageSize));}));
    const next=button('Next page',()=>run(async()=>{if(saved&&offset+pageSize<count)await show(offset+pageSize);}));
    prepare.disabled=previous.disabled=next.disabled=true;
    controls.append(prepare,reopen,previous,next);
    panel.append(status,controls,entry,node('p','hint','Directory metadata only. Source files are unchanged. Reopening does not rescan or establish source freshness.'));
    refresh().catch(e=>{status.textContent=String(e);});
    return panel;
}
function copySetPanel(){
    const panel=node('div','details-table'),result=node('div','message-box','Ready');
    const render=r=>{
        result.replaceChildren();
        if(r.state!=='matched'){result.textContent=r.state==='failed'?'Verification failed':'Ready to verify';return;}
        addDetail(result,'Verified bytes',r.bytes);
        addDetail(result,'Verified ranges',r.ranges);
        addDetail(result,'Available copies',String(r.available));
        addDetail(result,'Source mode',({single:'Single',dual:'Dual',multi:'MultiSource'})[r.mode]||'Unavailable');
        addDetail(result,'Recorded range failures',r.failures);
    };
    addDetail(panel,'Configured ordinary copies',String(selected.copies));
    panel.append(button('Verify file copy set',()=>run(async()=>{
        result.textContent='Verifying selected copies…';
        try{
            const r=await api('copy-verify');render(r);
            operation('Local copy set: '+r.bytes+' bytes match the reference.');
        }catch(e){result.textContent=String(e);operation('Local copy verification failed');throw e;}
    }),'btn primary'),result,node('p','detail-muted','Read-only verification against an independently selected reference. A successful result verifies the returned ranges, not each entire replica.'));
    api('copy-status').then(r=>{if(result.isConnected)render(r);}).catch(e=>{if(result.isConnected)result.textContent=String(e);});
    return panel;
}
function makeAdvanced(){
    const p=$('kraken-engine-settings');p.replaceChildren();const g=node('div','setting-grid');
    function select(label,values,initial){const w=node('div','setting-field');const l=node('label','',label);const s=node('select');for(const v of values){const o=node('option','',String(v));o.value=v;s.append(o)}s.value=initial;l.append(s);w.append(l);g.append(w);return s}
    const workers=select('Workers',[1,2,3,4],4),cache=select('RAM cache (MiB)',[0,2,4,8,16,32,64],8);workers.id='host-workers';cache.id='host-cache';
    const depth=select('Library scan depth',[1,2,3,4,5],5);depth.id='host-scan-depth';
    try{const saved=Number(localStorage.getItem('monkey.host.scan-depth.v1'));if(Number.isInteger(saved)&&saved>=1&&saved<=5)depth.value=String(saved);}catch(_){}
    const a=node('div','form-actions');a.append(button('Apply local settings',()=>run(async()=>{await api('settings',{workers:Number(workers.value),cache_mib:Number(cache.value)});operation('Local settings applied.');await refreshStatus(true);await refreshSettingsMode();await renderDetails();message('Local settings applied')}),'btn primary'),button('Clear RAM cache',()=>run(async()=>{await api('clear');operation('RAM cache cleared.');await refreshStatus();message('RAM cache cleared')})),button('Simulate pressure',()=>run(async()=>{await api('pressure',{enabled:true});operation('Simulated resource pressure enabled.');await refreshStatus()})),button('Release pressure',()=>run(async()=>{await api('pressure',{enabled:false});operation('Simulated resource pressure released.');await refreshStatus()})));
    const mode=node('p','detail-muted','Loading settings mode…');mode.id='host-settings-mode';
    a.append(button('Apply scan depth & rescan',()=>run(async()=>{
        const r=await api('scan-depth',{depth:Number(depth.value)});
        try{localStorage.setItem('monkey.host.scan-depth.v1',String(r.depth));}catch(_){}
        await loadLibrary();message('Scan depth applied: '+r.depth);
    })));
    p.append(g,a,mode,node('p','disclaimer','Local worker/RAM settings and directory scan depth are supported. Console-only settings require a platform adapter. Scan depth counts directories from each configured root.'));
    refreshSettingsMode();
}
async function refreshSettingsMode(){
    const target=$('host-settings-mode');
    try{
        const r=await api('settings-mode');
        const labels={session:'Session settings only',saved:'Saved private host settings',unsaved:'Settings will be saved when applied'};
        target.textContent=labels[r.mode]||'Settings mode unavailable';
    }catch(e){target.textContent='Settings mode unavailable: '+String(e);}
}
function cachePanel(guard){
    const panel=node('div','details-table');
    panel.append(node('h3','','BananaCache'));
    const output=node('div','details-table','Reading cache status…');
    const target=selected?.source==='local_fixture'?selected.id:undefined;
    const store=button('Cache selected generated dataset',()=>run(async()=>{
        if(target===undefined)throw Error('Select a generated dataset');
        try{
            const r=await api('cache-store',{id:target});
            operation('BananaCache: '+r.written+' written, '+r.existing+' existing, '+r.denied+' denied');
        }catch(e){operation('BananaCache store failed; some entries may have been written');throw e;}
        finally{await refreshStatus();}
    }));
    store.disabled=true;
    const rebuildAll=button('Rebuild all title SSD states',()=>run(async()=>{
        if(!confirm('Reset every cached title’s SSD availability bits? Payload files and write charges are preserved. Previously cached ranges will require new admission.'))return;
        try{
            const r=await api('archive-rebuild-all-state');
            operation('Reset '+r.titles+' title SSD states.');
            message('Reset '+r.titles+' title SSD states');
        }catch(e){operation('Rebuild interrupted; earlier title states may already be reset.');throw e;}
        finally{await refreshStatus();}
    }));
    rebuildAll.disabled=true;
    panel.append(output,store,rebuildAll,node('p','detail-muted','Explicit cache writes only. Original source files and saves are preserved.'));
    api('cache-status').then(r=>{
        output.replaceChildren();
        addDetail(output,'Persistent cache',r.enabled?'Enabled':'Not configured');
        if(r.enabled){
            for(const [k,v] of [['Used bytes',r.used_bytes],['Free bytes',r.free_bytes],
                ['Remaining lifetime write budget',r.remaining_writes],['Disk hits',r.disk_hits],
                ['Misses',r.misses],['Errors',r.errors]])addDetail(output,k,v);
            store.disabled=target===undefined||guard.maintenance_blocked;
            rebuildAll.disabled=guard.maintenance_blocked;
        }
    }).catch(e=>{output.textContent='Cache status unavailable: '+String(e);});
    return panel;
}
function preparedArchivePanel(archiveItem,engineProfile){
    const panel=node('div','details-table'),status=node('div','details-table','Preparing selected archive…');
    const page=node('div','action-stack'),detail=node('div','details-table','Choose an ordinary archive member.');
    const nav=node('div','form-actions');
    let start=0,total=0,memberRevision=0;
    async function showPage(next){
        const entries=await api('archive-page',{ordinal:next});
        if(!panel.isConnected)return;
        start=next;page.replaceChildren();
        for(const entry of entries){
            const label=entry.name+' · '+entry.length+' B'+(entry.packed?'':' · loose');
            page.append(button(label,()=>run(async()=>{
                const revision=++memberRevision;
                detail.textContent='Preparing selected member…';
                try{
                    const s=await api('archive-select',{ordinal:entry.ordinal});
                    detail.replaceChildren();
                    addDetail(detail,'Member',entry.name);
                    addDetail(detail,'State',s.packed==='0'?'Loose member — no packed map':
                        s.logical_bytes==='0'?'Empty member':'Physical map prepared');
                    for(const [k,v] of [['Logical bytes',s.logical_bytes],['Physical blocks',s.blocks],
                        ['Referenced volumes',s.volumes],['Stored bytes',s.stored_bytes],['Preparation (µs)',s.elapsed_us]])addDetail(detail,k,v);
                    const modeBox=node('div','details-table');
                    detail.append(modeBox);
                    const labels={geometry:'Geometry only — trusted digests not configured',
                        unavailable:'Unavailable',single:'Single',dual:'Dual',multi:'MultiSource',loose:'Verified loose source'};
                    const showMode=r=>{
                        modeBox.replaceChildren();
                        addDetail(modeBox,'Member source mode',labels[r.mode]||'Unknown');
                        if(r.refresh&&r.refresh!=='none')addDetail(modeBox,'Replica refresh',r.refresh);
                    };
                    const titleSourceBox=node('div','details-table');
                    detail.append(titleSourceBox);
                    const refreshTitleSources=async()=>{
                        const r=await api('archive-title-sources');
                        titleSourceBox.replaceChildren();
                        addDetail(titleSourceBox,'Title source mode',r.mode==='partial'?'Partially verified':labels[r.mode]||'Unprepared');
                        addDetail(titleSourceBox,'Verified volumes',r.verified+' / '+r.referenced);
                        addDetail(titleSourceBox,'Available volumes',r.available+' / '+r.referenced);
                        addDetail(titleSourceBox,'Pending checks / missing copies',r.pending+' / '+r.missing_copies);
                        if(panel.isConnected&&selected?.id===archiveItem.id){
                            observedMode=['single','dual','multi','unavailable'].includes(r.mode)?{id:archiveItem.id,mode:r.mode}:null;
                            renderLibrary();
                        }
                        return r;
                    };
                    showMode(s);await refreshTitleSources();
                    if(s.mode==='loose'){
                        const max=Math.min(Number(s.logical_bytes),Number.MAX_SAFE_INTEGER);
                        const [a,offset]=numeric('Read offset (bytes)',0,0,max);
                        const [b,length]=numeric('Read length (bytes)',Math.min(1048576,max),1,1048576);
                        const result=node('div','details-table');
                        detail.append(node('p','hint','Verified against the explicitly selected loose-file baseline. No decoder or SSD cache admission; no automatic loose replicas.'),a,b,
                            button('Read ordinary loose data',()=>run(async()=>{
                                if(!panel.isConnected||revision!==memberRevision||selected?.id!==archiveItem.id)return;
                                const off=Number(offset.value),len=Number(length.value);
                                if(!Number.isSafeInteger(off)||!Number.isSafeInteger(len)||off<0||len<1||len>1048576||off+len>max)throw Error('Invalid read range');
                                const r=await api('archive-read',{ordinal:entry.ordinal,offset:off,length:len});
                                result.replaceChildren();addDetail(result,'Verified bytes',r.bytes);addDetail(result,'Elapsed (µs)',r.elapsed_us);
                            })),result);
                    }else if(s.mode!=='geometry'){
                        for(const [k,v] of [['Packed RAM capacity',s.packed_ram],['Decoded RAM capacity',s.decoded_ram],
                            ['SSD cache',s.disk_enabled==='1'?'Attached':'Off'],['Learning',s.learning_enabled==='1'?'Enabled':'Off'],
                            ['Active workers',s.workers]])addDetail(detail,k,v);
                        const max=Math.min(Number(s.logical_bytes),Number.MAX_SAFE_INTEGER);
                        const preferenceItem={id:archiveItem.id,name:entry.name,size:max};
                        const prefKey=profileKey(preferenceItem);
                        let pref=profiles.get(prefKey);
                        if(!pref){try{pref=JSON.parse(localStorage.getItem(prefKey));}catch(_){}}
                        if(!validRange(pref,max)||pref.length<1)pref={offset:0,length:Math.min(1048576,max)};
                        const [a,offset]=numeric('Read offset (bytes)',pref.offset,0,max);
                        const [b,length]=numeric('Read length (bytes)',pref.length,1,1048576);
                        const save=button('Save member read settings',()=>{
                            const p={offset:Number(offset.value),length:Number(length.value)};
                            if(!validRange(p,max)||p.length<1){message('Invalid range',true);return;}
                            const stored=saveReadProfile(preferenceItem,p);
                            message(stored?'Read settings saved for this source and member':'Read settings saved for this session');
                        });
                        const result=node('div','details-table');
                        const copies=node('div','details-table');
                        const adviceStatus=node('p','detail-muted',engineProfile.server_assistance?'Server-guided SSD assistance ready':'Server-guided SSD assistance off');
                        const updateMirror=async()=>{
                            const m=await api('archive-title-cache-status');
                            mirrorStatus.textContent=m.available?'Title SSD state: '+m.present+' / '+m.blocks+' blocks':'Title SSD cache not configured';
                            const bitmap=await api('archive-bitmap-status');
                            mirrorStatus.textContent+=' · RAM bitmap '+bitmap.bytes+' B';
                            rebuildState.disabled=!m.available;compactState.disabled=!m.available;reclaimState.disabled=!m.available;

                        };
                        const mirrorStatus=node('p','detail-muted','SSD title state');
                        const rebuildState=button('Rebuild SSD state',()=>run(async()=>{
                            if(!confirm('Reset this title’s SSD availability bits? Existing data and write charges are preserved.'))return;
                            if(!panel.isConnected||revision!==memberRevision||selected?.id!==archiveItem.id)return;
                            await api('archive-rebuild-state');await updateMirror();
                        }));
                        rebuildState.disabled=true;
                        const compactState=button('Compact SSD state',()=>run(async()=>{
                            if(!panel.isConnected||revision!==memberRevision||selected?.id!==archiveItem.id)return;
                            const r=await api('archive-compact-state');await updateMirror();
                            message(r.changed?'SSD state compacted':'No state updates to compact');
                        }));
                        compactState.disabled=true;
                        const reclaimState=button('Release title SSD cache',()=>run(async()=>{
                            if(!confirm('Remove only this title’s private SSD cache data? Original files, saves and lifetime write budget are preserved.'))return;
                            if(!panel.isConnected||revision!==memberRevision||selected?.id!==archiveItem.id)return;
                            const r=await api('archive-reclaim-state');await updateMirror();await refreshStatus();
                            message('Released '+r.released_bytes+' bytes of SSD cache reservation');
                        }));
                        reclaimState.disabled=true;
                        let adviceScheduled=false;
                        const scheduleAdvice=()=>{
                            if(!engineProfile.server_assistance||adviceScheduled)return;
                            adviceScheduled=true;
                            const tick=async()=>{
                                if(!panel.isConnected||revision!==memberRevision||selected?.id!==archiveItem.id){adviceScheduled=false;return;}
                                if(busy||document.hidden||statusSnapshot?.pressure){setTimeout(tick,1000);return;}
                                let again=false;
                                await run(async()=>{
                                    const r=await api('archive-advice-step',{ordinal:entry.ordinal});
                                    adviceStatus.textContent='Server SSD assistance: '+r.state+' · '+r.pending+' queued';
                                    await updateMirror();
                                    again=r.pending>0;
                                });
                                if(again)setTimeout(tick,500);else adviceScheduled=false;
                            };
                            setTimeout(tick,500);
                        };
                        const refreshCopies=async()=>{
                            const r=await api('archive-copies',{ordinal:entry.ordinal});
                            copies.replaceChildren();addDetail(copies,'Pending replica checks',r.pending);
                            for(const side of r.copies){
                                const rate=Number(side.bytes_per_second);
                                addDetail(copies,'Volume '+side.volume+' / '+(side.network?'LAN':'Local')+' #'+(side.side+1),
                                    (side.available?'Available':'Unavailable')+' · '+(rate?(rate/1048576).toFixed(1)+' MiB/s':'Not measured')+
                                    ' · '+side.failed+' failures');
                            }
                            const title=await refreshTitleSources();
                            return {...r,title};
                        };
                        let reconnectScheduled=false;
                        const scheduleReconnect=()=>{
                            if(!engineProfile.reconnect||reconnectScheduled)return;
                            reconnectScheduled=true;
                            const tick=async()=>{
                                if(!panel.isConnected||revision!==memberRevision||selected?.id!==archiveItem.id){reconnectScheduled=false;return;}
                                if(busy||document.hidden||statusSnapshot?.pressure){setTimeout(tick,1000);return;}
                                let again=true;
                                await run(async()=>{
                                    const r=await refreshMode('archive-idle-refresh');
                                    const info=await refreshCopies();
                                    again=r.refresh==='paused'||info.title.pending>0||info.title.missing_copies>0;
                                });
                                if(again&&panel.isConnected&&revision===memberRevision)setTimeout(tick,1000);
                                else reconnectScheduled=false;
                            };
                            setTimeout(tick,500);
                        };
                        const refreshMode=async(action='archive-mode')=>{
                            const r=await api(action,{ordinal:entry.ordinal});
                            showMode(r);readButton.disabled=!['single','dual','multi'].includes(r.mode);
                            return r;
                        };
                        let prefetchScheduled=false;
                        const schedulePrefetch=()=>{
                            if(!networkConfig.enabled||!networkConfig.prefetch||prefetchScheduled)return;
                            prefetchScheduled=true;
                            setTimeout(async()=>{
                                prefetchScheduled=false;
                                if(!panel.isConnected||revision!==memberRevision||selected?.id!==archiveItem.id||busy||document.hidden||statusSnapshot?.pressure)return;
                                await run(()=>api('archive-prefetch-step',{ordinal:entry.ordinal}));
                            },250);
                        };
                        const readButton=button('Read ordinary data',()=>run(async()=>{
                            const off=Number(offset.value),len=Number(length.value);
                            if(!Number.isSafeInteger(off)||!Number.isSafeInteger(len)||off<0||len<1||len>1048576||off+len>max)
                                throw Error('Invalid read range');
                            try{
                                const r=await api('archive-read',{ordinal:entry.ordinal,offset:off,length:len});
                                result.replaceChildren();
                                for(const [k,v] of [['Read bytes',r.bytes],['Elapsed (µs)',r.elapsed_us],
                                    ['Source reads',r.source_reads],['Packed RAM hits',r.packed_hits],
                                    ['Decoded RAM hits',r.decoded_hits],['SSD hits',r.disk_hits]])addDetail(result,k,v);
                            }finally{scheduleReconnect();scheduleAdvice();await refreshMode();await refreshCopies();await refreshStatus();schedulePrefetch();}
                        }));
                        readButton.disabled=s.mode==='unavailable';
                        const assist=button('Fill SSD cache for selected range',()=>run(async()=>{
                            const off=Number(offset.value),len=Number(length.value);
                            if(!Number.isSafeInteger(off)||!Number.isSafeInteger(len)||off<0||len<1||len>1048576||off+len>max)throw Error('Invalid read range');
                            const r=await api('archive-assist',{ordinal:entry.ordinal,offset:off,length:len});
                            result.replaceChildren();
                            for(const [k,v] of [['Cache written',r.written],['Already cached',r.existing],['Denied by budget / policy',r.denied]])addDetail(result,k,v);
                            await refreshCopies();await refreshStatus();
                        }));
                        assist.disabled=!engineProfile.assistance||s.disk_enabled!=='1';
                        detail.append(a,b,save,readButton,button('Refresh replica state',()=>run(async()=>{await refreshMode('archive-refresh');await refreshCopies();})),assist,result,copies,adviceStatus,mirrorStatus,rebuildState,compactState,reclaimState);
                        const group=groupLibrary(items).find(g=>g.id===groupKey(archiveItem));
                        const alternatives=(group?.sources||[]).filter(s=>s.id!==archiveItem.id&&s.format===archiveItem.format&&
                            ['local_archive','network_archive'].includes(s.source));
                        if(alternatives.length){
                            const switchBox=node('div','details-table');
                            switchBox.append(node('h3','','Verified primary source switch'),
                                node('p','hint','Checks the same archive revision and existing volume evidence before replacing the current read session. Not a Home registration.'));
                            for(const target of alternatives){
                                switchBox.append(button('Switch to '+sourceLabel(target)+' · '+target.name,()=>run(async()=>{
                                    if(!panel.isConnected||revision!==memberRevision||selected?.id!==archiveItem.id)return;
                                    const state=await api('archive-switch-status');
                                    if(!state.verified||state.blocked||String(state.ordinal)!==String(entry.ordinal))throw Error('Source switch unavailable or paused');
                                    const switched=await api(target.source==='network_archive'?'network-switch':'archive-switch-local',
                                        {generation:target.generation,ordinal:target.ordinal});
                                    if(switched.format!==target.format)throw Error('Unexpected switch response');
                                    chooseLibrarySource(target);renderLibrary();await renderDetails(true);
                                    operation('Verified primary switched: '+target.name);
                                    message('Verified primary switched');
                                })));
                            }
                            detail.append(switchBox);
                        }
                        await refreshCopies();await updateMirror();
                        scheduleReconnect();
                    }
                    operation('Ordinary archive member prepared: '+entry.name);
                }catch(e){detail.textContent=String(e);throw e;}
            })));
        }
        previous.disabled=start===0;following.disabled=start+3>=total;
    }
    const previous=button('Previous',()=>run(()=>showPage(Math.max(0,start-3))));
    const following=button('Next',()=>run(()=>showPage(start+3)));
    previous.disabled=true;following.disabled=true;nav.append(previous,following);
    panel.append(node('h3','','Archive preparation'),status,page,nav,detail,
        node('p','detail-muted','Prepared index and selected physical geometry are retained in the ordinary host session. Configured independent volume fingerprints enable the ordinary verified read path; geometry alone does not establish content identity.'));
    api('archive-prepare').then(async s=>{
        if(!panel.isConnected)return;
        const layout=await api('archive-layout-status');
        if(!panel.isConnected)return;
        status.replaceChildren();total=Number(s.files);
        addDetail(status,'Index storage',layout.storage==='disk'?'Persistent fixed-storage index':'Host memory catalogue');
        addDetail(status,'Index reused',layout.storage==='disk'?(layout.reused?'Yes':'New'):'Not configured');
        addDetail(status,'Matching whole-archive layouts',String(1+layout.local+layout.network));
        addDetail(status,'LAN layout matches',layout.network);
        addDetail(status,'Rejected / unavailable layouts',layout.rejected);
        for(const [k,v] of [['State','Complete structural catalogue'],['Format',s.format.toUpperCase()],['Files',s.files],
            ['Declared chunks',s.chunks],['Volumes',s.volumes],['Logical bytes',s.logical_bytes],
            ['Mapped packed files',s.mapped_files],['Empty packed files',s.empty_files],['Loose files (not mapped)',s.loose_files],
            ['Mapped block references',s.block_references],['Referenced volumes',s.referenced_volumes],
            ['Mapped logical bytes',s.mapped_logical_bytes],['Referenced stored bytes',s.referenced_stored_bytes],
            ['Preparation (µs)',s.elapsed_us]])addDetail(status,k,v);
        await showPage(0);
    }).catch(e=>{if(panel.isConnected)status.textContent='Preparation failed: '+String(e);});
    return panel;
}
function archivePanel(){
    const panel=node('div','details-table');
    panel.append(node('h3','','Archive operations'));
    const output=node('div','details-table','Reading cached archive status…');
    const actions=node('div','form-actions');
    const display=r=>{
        output.replaceChildren();
        const states={unconfigured:'No local archive selected at startup',ready:'Ready for explicit audit',failed:'Last audit failed',report:'Last completed audit'};
        addDetail(output,'State',states[r.state]||'Unknown');
        if(r.state==='report'){
            for(const [k,v] of [['Format',r.format.toUpperCase()],['Files',r.files],
                ['Declared chunks',r.chunks],['Volumes',r.volumes],['Index bytes',r.index_bytes],
                ['Logical bytes',r.logical_bytes],['Raw references',r.raw_blocks],
                ['Compressed references',r.compressed_blocks],['Referenced stored bytes',r.referenced_stored_bytes],
                ['Referenced logical bytes',r.referenced_logical_bytes],['Unchecked loose files',r.loose_files],
                ['Decode audit',r.decode_checked?'Completed':'Not requested']])addDetail(output,k,v);
        }
        for(const b of actions.querySelectorAll('button'))b.disabled=r.state==='unconfigured';
    };
    const audit=mode=>run(async()=>{
        output.textContent='Auditing selected local archive…';
        try{display(await api('archive-audit',{mode}));operation('Local archive audit completed: '+mode);}
        catch(e){output.textContent='Archive audit failed: '+String(e);operation('Local archive audit failed');throw e;}
    });
    actions.append(button('Inspect structure',()=>audit('structure')),button('Decode audit',()=>audit('decode')));
    for(const b of actions.querySelectorAll('button'))b.disabled=true;
    panel.append(output,actions,node('p','detail-muted','Read-only local audit; does not mount, install, authenticate or launch content. Decode audit may take time.'));
    api('archive-status').then(display).catch(e=>{output.textContent='Archive status unavailable: '+String(e)});
    const comparison=node('div','details-table','Reading comparison status…');
    const compare=button('Compare configured members with originals',()=>run(async()=>{
        comparison.textContent='Comparing decoded bytes with the original…';
        try{
            showComparison(await api('compare-member'));
            operation('All configured archive comparisons matched');
        }catch(e){comparison.textContent='Comparison failed: '+String(e);operation('Archive comparison failed');throw e;}
    }));
    compare.disabled=true;
    function showComparison(r){
        comparison.replaceChildren();
        const labels={unconfigured:'No original/member configured',ready:'Ready for comparison',failed:'Last comparison failed',matched:'Byte-for-byte match'};
        addDetail(comparison,'Original comparison',labels[r.state]||'Unknown');
        if(r.state==='matched'){
            addDetail(comparison,'Compared members',String(r.members??1));
            addDetail(comparison,'Compared bytes',r.bytes);
            addDetail(comparison,'Read windows',r.windows);
            addDetail(comparison,'Elapsed (µs)',r.elapsed_us);
        }
        compare.disabled=r.state==='unconfigured';
    }
    panel.append(comparison,compare);
    api('compare-status').then(showComparison).catch(e=>{comparison.textContent='Comparison unavailable: '+String(e);});
    return panel;
}
// Host observations are not native platform capabilities. Keep them separate
// even when all ordinary data tests pass.
function maintenanceLabel(guard){
    if(!guard.maintenance_blocked)return 'Available (host maintenance)';
    const reasons=[];
    if(guard.manual_pause)reasons.push('manual pause');
    if(guard.foreground_busy)reasons.push('foreground work');
    if(guard.pressure)reasons.push('resource pressure');
    return 'Paused — '+(reasons.join(', ')||'maintenance veto');
}
function sourceGuardLabel(application,guard,sourceSwitch){
    if(guard.maintenance_blocked||sourceSwitch.blocked)return 'Paused — maintenance veto';
    if(application.preview!=='prepared'||!sourceSwitch.verified)return 'No verified read session';
    return 'Verified read-session replacement available';
}
// The same backend operation serves closing and preparing removable-device
// removal. Do not clear the UI selection until closure is confirmed.
async function closeReaderConfirmed(call){
    await call('archive-close');
    const status=await call('application-status');
    if(status.preview!=='closed')throw Error('Read-session release not confirmed');
}
async function refreshStatus(syncSettings=false){
    const snapshot=await api('snapshot');
    const s=snapshot.status;
    const guard=await api('guard-status');
    const home=await api('home-status');
    const application=await api('application-status');
    const sourceSwitch=await api('archive-switch-status');
    const scan=await api('scan-report');
    const diag=await api('diagnostics-status');
    const learned=await api('learning-blocks');
    if(!statusSnapshot||syncSettings===true){
        $('host-workers').value=String(s.configured_workers);
        $('host-cache').value=String(s.configured_ram_bytes/1048576);
    }
    statusSnapshot=s;text('engine-state','Local reader ready');$('engine-dot').className='dot good';text('engine-note','Monkey Engine · Linux / WSL');text('platform-badge','LINUX HOST LAB');
    text('system-env','Linux / WSL');text('system-explain','Portable Controller · independently verified fixture data');text('system-generation','Library '+s.library_generation);text('system-sources',String(items.length));text('system-modules','Controller / ZSTD / RAM / Learning / inventory');
    const p=$('monkey-system-tools');p.replaceChildren();
    for(const [k,v] of Object.entries(s)){const row=node('div','detail-line');row.append(node('span','',k.replaceAll('_',' ')),node('strong','',String(v)));p.append(row)}
    const sourcePanel=node('div','details-table');
    sourcePanel.append(node('h3','','Local fixture source'));
    try{
        const source=snapshot.source;
        const states={no_read_observed:'Not yet read',last_read_succeeded:'Last read succeeded',failure_recorded:'Failure recorded'};
        for(const [k,v] of [['Recorded state',states[source.state]||'Unknown'],
            ['Packed source length',number(source.length)+' bytes'],
            ['Successful physical reads',number(source.successful_reads)],
            ['Failed physical reads',number(source.failed_reads)],
            ['Physical bytes read',number(source.physical_bytes)+' bytes'],
            ['Last physical read',source.last_read_us===null?'Not measured':(source.last_read_us/1000).toFixed(3)+' ms'],
            ['Recovery attempts',number(source.recovery_attempts)]])addDetail(sourcePanel,k,v);
    }catch(e){sourcePanel.append(node('p','detail-muted','Source telemetry unavailable: '+String(e)));}
    const geometryPanel=node('div','details-table');
    geometryPanel.append(node('h3','','Generated fixture geometry (diagnostic snapshot)'));
    try{
        const g=snapshot.geometry;
        for(const [k,v] of [['Volumes',g.volumes],['Extents',g.extents],
            ['Volume bytes',g.volume_bytes],['Referenced bytes',g.referenced_bytes],
            ['Covered bytes',g.covered_bytes],['Overlap bytes',g.overlap_bytes],
            ['Uncovered bytes',g.uncovered_bytes],['Gaps',g.gaps],
            ['Duplicate references',g.duplicate_extents]])addDetail(geometryPanel,k,number(v));
    }catch(e){geometryPanel.append(node('p','detail-muted','Geometry unavailable: '+String(e)));}
    const guardPanel=node('div','details-table');
    guardPanel.append(node('h3','','System maintenance / NativeGuard'));
    addDetail(guardPanel,'Maintenance',maintenanceLabel(guard));
    addDetail(guardPanel,'NativeSleep','Native console observation unavailable in host build');
    addDetail(guardPanel,'Manual pause',guard.manual_pause?'On':'Off');
    addDetail(guardPanel,'Resource pressure',guard.pressure?'On':'Off');
    addDetail(guardPanel,'Foreground busy',guard.foreground_busy?'Yes':'No');
    addDetail(guardPanel,'SourceGuard (ordinary data)',sourceGuardLabel(application,guard,sourceSwitch));
    addDetail(guardPanel,'Native events','Platform adapter unavailable');
    addDetail(guardPanel,'Home service',home.state==='unavailable'?'Platform adapter unavailable':home.state);
    addDetail(guardPanel,'Home ownership',home.ownership);
    addDetail(guardPanel,'Read session',application.preview);
    addDetail(guardPanel,'Session generation',application.generation);
    addDetail(guardPanel,'Native Mount / Launch','Platform adapter unavailable');
    addDetail(guardPanel,'Package handling','Read-only metadata; native installation unavailable');
    addDetail(guardPanel,'Application data','Shared ordinary archive reader');
    addDetail(guardPanel,'Native AMPR ABI','Unavailable');
    addDetail(guardPanel,'PlayGo','Per-title preference only; native application unavailable');
    addDetail(guardPanel,'FakeLib / Backport','Not applied');
    addDetail(guardPanel,'USB device eject','Unavailable; OS safe removal after reader close');
    addDetail(guardPanel,'Persistent native Home journal','Unavailable');
    guardPanel.append(button(guard.manual_pause?'Resume maintenance':'Pause maintenance',()=>run(async()=>{
        await api('maintenance',{enabled:!guard.manual_pause});
        await refreshStatus();
    })));
    guardPanel.append(button('Cancel queued operations',()=>run(async()=>{
        const r=await api('cancel-queued');
        operation('Cancelled '+r.candidates+' pending replica candidates and '+r.advice+' SSD advice entries.');
        await refreshStatus();
    })));
    async function releaseReader(){
        if(!confirm('Close the current Monkey read session and save Learning? For USB removal, use the operating system’s safe removal function afterwards.'))return;
        await closeReaderConfirmed(api);
        selected=null;observedMode=null;renderLibrary();
        const details=$('source-details');details.replaceChildren(node('h3','','Choose a source to open a new read session.'));
        await refreshStatus();
        operation('Monkey read session closed. No source deletion or device ejection. Other device users are not checked.');
    }
    guardPanel.append(button('Close read session / prepare USB removal',()=>run(releaseReader)));
    const scanPanel=node('div','details-table');scanPanel.append(node('h3','','Local storage inventory (last explicit scan)'));
    if(scan.state==='scanned'){
        for(const [k,v] of [['Scan depth',scan.depth],['Visited entries',scan.visited],['Skipped links',scan.skipped_links],
            ['Regular files',scan.files],['Logical bytes',scan.logical_bytes]])addDetail(scanPanel,k,v);
    }else scanPanel.append(node('p','detail-muted','No completed scan.'));
    scanPanel.append(node('p','hint','Logical bytes in the bounded local scan, not allocated disk space, free capacity or installed Home storage. Status refresh does not rescan.'));
    const learningPanel=node('div','details-table');
    learningPanel.append(node('h3','','Current revision · Learning evidence'));
    if(!learned.blocks.length)learningPanel.append(node('p','detail-muted','No repeated slow block observations retained for this revision.'));
    for(const b of learned.blocks)addDetail(learningPanel,'Block '+b.ordinal,'Local '+b.local+'/8 · LAN '+b.lan+'/8 recent slow observations');
    const diagSummary=node('div','details-table');
    diagSummary.append(node('h3','','Optional diagnostics'));
    addDetail(diagSummary,'Module',diag.state);addDetail(diagSummary,'Retained session reports',diag.reports);
    diagSummary.append(button('Open Runtime Modules',()=>openView('modules')));
    p.append(guardPanel,scanPanel,sourcePanel,geometryPanel,cachePanel(guard),learningPanel,diagSummary,button('Refresh status',()=>run(refreshStatus)));
    text('latest-operation',latestOperation);
    const modules=$('module-list');modules.replaceChildren();
    const cache=s.ram_capacity_bytes?number(s.ram_used_bytes)+' / '+number(s.ram_capacity_bytes)+' bytes':'Disabled';
    const rows=[['Shared Controller',number(s.completed_batches)+' completed batches · '+number(s.source_digest_checks)+' digest checks'],
        ['Bounded RAM cache',cache+' · '+number(s.ram_hits)+' hits'],
        ['Packed and decoded RAM',number(s.packed_ram_bytes)+' / '+number(s.decoded_ram_bytes)+' bytes · '+number(s.packed_ram_hits)+' / '+number(s.decoded_ram_hits)+' hits'],
        ['Learning',number(s.learning_reads)+' physical read observations · '+s.learning_entries+' / '+s.learning_limit+' entries'],
        ['Persistent local workers',s.active_workers+' / '+s.configured_workers+' active'],
        ['Multipart source',number(s.delivered_bytes)+' delivered bytes'],
        ['Library inventory','Generation '+s.library_generation+' · '+s.library_errors+' errors'],
        ['Format header probe','Inspected during explicit library refresh']];
    text('module-count',rows.length+' host components');
    for(const [name,detail] of rows){
        const m=node('div','module'),body=node('div','module-body');
        body.append(node('b','',name),node('small','',detail));m.append(node('div','module-avatar','✓'),body,node('span','module-tag','Host'));modules.append(m);
    }
    await renderComponentBundles(modules);
    await renderDiagnosticsModule(modules,diag,application);
}
async function renderComponentBundles(modules){
    const panel=node('div','details-table');
    panel.append(node('h3','','External component inventory'));
    panel.append(node('p','hint','User-supplied files only. Empty by default. Inspection does not activate or load any library.'));
    modules.append(panel);
    try{
        const catalog=await api('archive-preparation-status');
        const readiness=node('div','details-table');
        readiness.append(node('h3','','Archive data preparation'));
        addDetail(readiness,'Archive catalogue',catalog.archive.catalogue_prepared?'Prepared · '+number(catalog.archive.files)+' members':'Not prepared');
        addDetail(readiness,'Selected member',catalog.archive.member_prepared?'Prepared · '+number(catalog.archive.member_bytes)+' bytes':'Not prepared');
        addDetail(readiness,'Native execution','Unverified');
        panel.append(readiness);
        addDetail(panel,'Physical host directory',catalog.root);
        panel.append(button('Create missing component folders',()=>run(async()=>{
            await api('component-initialize');
            operation('Private component folders ready. No files copied or removed.');
            await refreshStatus();
        })),button('Refresh component inventory',()=>run(refreshStatus)));
        if(catalog.inventory_error)panel.append(node('p','hint','Inventory unavailable: '+catalog.inventory_error));
        if(catalog.preferences_error)panel.append(node('p','hint','Inspection preferences unavailable: '+catalog.preferences_error));
        for(const category of catalog.categories){
            const section=node('div','details-table');
            section.append(node('h3','',category.kind));
            addDetail(section,'Directory',category.root);
            addDetail(section,'Expected filename',category.filename);
            const select=node('select','');
            const placeholder=node('option','','None selected');placeholder.value='';select.append(placeholder);
            for(const version of category.versions){
                const option=node('option','',version);option.value=version;select.append(option);
            }
            const previous=catalog.inspection_preferences?.[category.kind]||'';
            select.value=category.versions.includes(previous)?previous:'';
            const result=node('div','details-table');
            result.append(node('p','hint',category.versions.length?'Choose a version to inspect.':'Empty or missing category directory.'));
            const inspect=button('Inspect',()=>run(async()=>{
                const version=select.value;
                result.replaceChildren(node('p','hint','Inspecting '+version+'…'));
                try{
                    const info=await api('component-kind-inspect',{kind:category.kind,version});
                    if(select.value!==version)return;
                    result.replaceChildren();
                    for(const component of info.components){
                        addDetail(result,'Filename',component.name);
                        addDetail(result,'Size',number(component.bytes)+' bytes');
                        addDetail(result,'SHA-256',component.sha256);
                    }
                    addDetail(result,'Status','Inspected; not loaded');
                }catch(e){result.replaceChildren(node('p','hint',String(e)));}
            }));
            inspect.disabled=!select.value;
            select.disabled=!category.versions.length;
            select.addEventListener('change',()=>{
                inspect.disabled=!select.value;
                result.replaceChildren(node('p','hint','Not inspected'));
            });
            const save=button('Remember inspection choice',()=>run(async()=>{
                await api('component-inspection-preference',{kind:category.kind,version:select.value});
                operation('Inventory inspection preference saved.');
                await refreshStatus();
            }));
            save.disabled=Boolean(catalog.preferences_error);
            if(previous&&!category.versions.includes(previous))
                section.append(node('p','hint','Previously selected folder is missing: '+previous));
            section.append(select,inspect,save,result);panel.append(section);
        }
        addDetail(panel,'Runtime activation','Unavailable — no supported loader connected');
    }catch(e){panel.append(node('p','hint','Component inventory unavailable: '+String(e)));}
}
async function renderDiagnosticsModule(modules,diag,application){
    const panel=node('div','details-table');
    panel.append(node('h3','','Monkey Diagnostics · local client'));
    addDetail(panel,'State',diag.state);addDetail(panel,'Collector allocation',diag.allocated_bytes+' B');
    panel.append(node('p','hint','Optional Linux/WSL test module. Measurements describe actual ordinary archive preview reads, not console execution. Source wait includes verification; local hardware type is not inferred.'));
    if(diag.state!=='unavailable'){
        panel.append(button(diag.state==='loaded'?'OFF · unload':'ON · load',()=>run(async()=>{
            try{await api('diagnostics-config',{enabled:diag.state!=='loaded'});}
            finally{await refreshStatus();}
        })));
    }
    if(diag.state==='loaded'){
        panel.append(button('Reset module statistics',()=>run(async()=>{await api('diagnostics-reset');await refreshStatus();})),
            button('Refresh measurements',()=>run(refreshStatus)));
        const labels={local_read:'Local source',lan_read:'LAN source',packed_ram:'Packed RAM hits',decoded_ram:'Decoded RAM hits',
            disk_cache:'Private disk cache lookups',promoted_ram:'Promoted RAM hits',batch_processing:'Batch processing',preview_delivery:'Preview delivery',failed_batch:'Failed batches'};
        for(let i=0;i<diag.reports;i++){
            const r=await api('diagnostics-report',{index:i});
            const current=r.generation===application.generation&&application.preview==='prepared';
            const report=node('div','details-table');
            report.append(node('h3','',(current?'Current · '+(selected?.title||'Selected archive'):'Previous preview')+' · session '+r.generation));
            addDetail(report,'Archive revision',r.revision);
            for(const [stage,t] of Object.entries(r.stages)){
                if(t.samples==='0')continue;
                const elapsed=Number(t.elapsed_us);
                const rate=elapsed>0&&Number(t.bytes)>0?' · '+(Number(t.bytes)*1000000/elapsed/1048576).toFixed(2)+' MiB/s (summed intervals)':'';
                addDetail(report,labels[stage]||stage,number(t.samples)+' samples · '+number(t.bytes)+' B'+(elapsed>0?' · '+number(t.elapsed_us)+' µs':' · time not measured')+rate);
            }
            for(const b of r.slow_blocks)addDetail(report,'Slow block '+b.ordinal,'Local '+b.local.samples+' · LAN '+b.lan.samples+' waits ≥ 25 ms');
            if(r.dropped_slow!=='0')addDetail(report,'Unretained slow observations',r.dropped_slow);
            panel.append(report);
        }
        if(!diag.reports)panel.append(node('p','detail-muted','Waiting for ordinary archive reads. No synthetic traffic generated.'));
    }else panel.append(node('p','detail-muted','No active collector or raw statistics. Accepted Learning evidence is independent.'));
    modules.append(panel);
}
function readNetworkForm(){
    return {enabled:$('bn-enabled').checked,host:$('bn-host').value.trim(),port:Number($('bn-port').value),root:$('bn-root').value.trim(),scan_depth:Number($('bn-scan_depth').value),timeout_sec:Number($('bn-timeout_sec').value),reconnect:$('bn-reconnect').checked,workers:Number($('bn-workers').value),ram_mib:Number($('bn-ram_mib').value),prefetch:$('bn-prefetch').checked,cache_limit_mib:Number($('bn-cache_limit_mib').value),debug:$('bn-debug').checked,logging:$('bn-logging').checked};
}
function fillNetworkForm(){
    $('bn-enabled').checked=networkConfig.enabled;$('bn-host').value=networkConfig.host;
    $('bn-port').value=String(networkConfig.port);$('bn-root').value=networkConfig.root;$('bn-scan_depth').value=String(networkConfig.scan_depth);
    $('bn-timeout_sec').value=String(networkConfig.timeout_sec);$('bn-reconnect').checked=networkConfig.reconnect;$('bn-workers').value=String(networkConfig.workers);
    $('bn-ram_mib').value=String(networkConfig.ram_mib);$('bn-prefetch').checked=networkConfig.prefetch;$('bn-cache_limit_mib').value=String(networkConfig.cache_limit_mib);
    $('bn-debug').checked=networkConfig.debug;$('bn-logging').checked=networkConfig.logging;
}
async function openNetworkTitleProfile(item){
    if(!networkItems.some(x=>x.id===item.id&&x.generation===item.generation))throw Error('Network catalogue changed; rescan');
    if(!/^title:/.test(groupKey(item)))throw Error('Verified title ID required for a persistent profile');
    const state=await loadSystemProfile(item);
    openDialog(item.title,'Network title profile · '+item.title_id);
    const target=$('dialog-content');
    target.append(node('p','detail-muted','Shared title preferences for local and network sources. Saving does not reopen the reader. Changes apply when the title is opened again.'));
    if(state==='unavailable'){
        target.append(node('p','detail-muted','Persistent title profiles unavailable. Start with a private profile or cache directory.'));
        return;
    }
    target.append(engineProfilePanel(item,{reopen:false,requireDisk:true}),playgoPreferencePanel(item));
    target.append(node('p','detail-muted','Transport-wide timeout, worker limit, RAM size and prefetch are configured in Network Settings. Native PlayGo application requires the platform service.'));
}
function paintNetworkCatalogue(){
    const target=$('bn-games');target.replaceChildren();
    const q=$('bn-search').value.toLowerCase();
    for(const item of networkItems.filter(x=>(x.title+' '+(x.title_id||'')+' '+x.name).toLowerCase().includes(q))){
        const row=node('div','detail-line');
        row.append(node('span','',item.title+' · '+(item.title_id||'Unknown ID')),
            node('strong','',item.format?.toUpperCase()||'Unknown'),
            button('Open in Banana Drive',()=>run(async()=>{
                const current=items.find(x=>x.id===item.id&&x.generation===item.generation);
                if(!current)throw Error('Network catalogue changed; rescan');
                chooseLibrarySource(current);openView('library');await renderDetails();
            })));
        const profileButton=button('Title profile',()=>run(()=>openNetworkTitleProfile(item)));
        profileButton.disabled=!/^title:/.test(groupKey(item));
        row.append(profileButton);
        target.append(row);
    }
    if(!target.children.length)target.append(node('p','detail-muted','No matching network entries.'));
    text('bn-count',String(networkItems.length));
}
async function paintNetworkFolders(generation,start=0){
    const page=await api("network-folders",{generation,start});
    if(page.generation!==generation||page.start!==start||!Array.isArray(page.folders)||page.folders.length!==Math.min(16,page.total-start))throw Error("Network folder catalogue changed");
    const target=$("bn-folders");target.replaceChildren();
    for(const folder of page.folders){
        target.append(button(folder.split("/").pop(),()=>run(async()=>{
            $("bn-root").value=folder;await configureNetwork(readNetworkForm(),true);
        })));
    }
    if(start>0)target.append(button("Previous folders",()=>run(()=>paintNetworkFolders(generation,Math.max(0,start-16)))));
    if(start+16<page.total)target.append(button("More folders",()=>run(()=>paintNetworkFolders(generation,start+16))));
    if(!page.total)target.append(node("p","detail-muted","No further title folders in this source."));
}
function networkProgress(title,detail,value){
    text('bn-progress-title',title);text('bn-progress-file',detail);
    const p=$('bn-progress');if(value===null)p.removeAttribute('value');else p.value=value;
}
async function configureNetwork(config,scan){
    networkProgress('Applying network settings','Validating configuration',null);
    let status;
    try{status=await api('network-config',config);}catch(e){networkProgress('Settings rejected','Configuration was not applied',0);throw e;}
    networkConfig={enabled:status.enabled,host:status.host,port:status.port,root:status.root,scan_depth:status.scan_depth,timeout_sec:status.timeout_sec,reconnect:status.reconnect,workers:status.workers,ram_mib:status.ram_mib,prefetch:status.prefetch,cache_limit_mib:status.cache_limit_mib,debug:status.debug,logging:status.logging};
    fillNetworkForm();
    try{localStorage.setItem('monkey.host.network.v1',JSON.stringify(networkConfig));}catch(_){}
    if(status.settings_state==='unsaved')message('Network settings applied for this session, but saving to disk failed.',true);
    networkItems=[];
    text("bn-folders","No current folder catalogue.");
    text('bn-connection',status.enabled?'Not tested':'Disabled');
    try{
        if(scan&&status.enabled){
            text('bn-operation-feedback','Reading server catalogue…');networkProgress('Scanning','Reading server catalogue',null);
            const result=await api('network-scan');
            await paintNetworkFolders(result.generation);
            const next=[];
            for(let start=0;start<result.count;start+=4){
                networkProgress('Scanning','Reading entries '+Math.min(start+4,result.count)+' / '+result.count,100*start/Math.max(1,result.count));
                const page=await api('network-page',{generation:result.generation,start});
                if(page.generation!==result.generation||page.start!==start||page.total!==result.count||
                    page.entries.length!==Math.min(4,result.count-start))throw Error('Network catalogue changed');
                const endpoint=result.endpoint;
                if(typeof endpoint!=='string'||!endpoint)throw Error('Missing resolved LAN endpoint');
                for(const e of page.entries){
                    const parts=e.path.split('/');parts.pop();
                    next.push({...e,id:'network:'+endpoint+'/'+e.path,name:e.path,title:e.title_name||parts.pop()||e.path,
                        source:'network_archive',endpoint,generation:result.generation});
                }
            }
            networkItems=next;text('bn-connection','Connected');text('bn-operation-feedback','Network catalogue loaded: '+next.length+' entries');
            text('rc3-network-summary','Connected · '+next.length+' network entries');networkProgress('Complete',next.length+' network entries',100);
        }else{
            text('bn-operation-feedback',status.enabled?'Saved. Check connection to load the catalogue.':'Network disabled');
            text('rc3-network-summary',status.enabled?'Not tested':'Network disabled');networkProgress(status.enabled?'Settings saved':'Disabled','No active scan',0);
        }
    }catch(e){
        text('bn-connection','Unavailable');text('rc3-network-summary','Network unavailable');networkProgress('Scan failed','Check connection and scan again',0);
        text('bn-operation-feedback',String(e));networkItems=[];text("bn-folders","No current folder catalogue.");throw e;
    }finally{
        paintNetworkCatalogue();await loadLibrary();
    }
}
function initNetwork(){
    try{
        const saved=JSON.parse(localStorage.getItem('monkey.host.network.v1'));
        if(saved&&typeof saved.enabled==='boolean'&&typeof saved.host==='string'&&
            Number.isInteger(saved.port)&&saved.port>0&&saved.port<=65535&&typeof saved.root==='string'){
            networkConfig={enabled:saved.enabled,host:saved.host,port:saved.port,root:saved.root,scan_depth:Number.isInteger(saved.scan_depth)&&saved.scan_depth>=1&&saved.scan_depth<=10?saved.scan_depth:5,timeout_sec:Number.isInteger(saved.timeout_sec)&&saved.timeout_sec>=1&&saved.timeout_sec<=60?saved.timeout_sec:10,reconnect:typeof saved.reconnect==='boolean'?saved.reconnect:true,workers:Number.isInteger(saved.workers)&&saved.workers>=1&&saved.workers<=8?saved.workers:4,ram_mib:Number.isInteger(saved.ram_mib)&&saved.ram_mib>=32&&saved.ram_mib<=512?saved.ram_mib:128,prefetch:typeof saved.prefetch==='boolean'?saved.prefetch:true,cache_limit_mib:Number.isInteger(saved.cache_limit_mib)&&saved.cache_limit_mib>=32&&saved.cache_limit_mib<=4096?saved.cache_limit_mib:1024,debug:saved.debug===true,logging:saved.logging===true};
        }
    }catch(_){}
    fillNetworkForm();
    for(const id of ['bn-enabled','bn-host','bn-port','bn-root','bn-scan_depth','bn-timeout_sec','bn-reconnect','bn-workers','bn-ram_mib','bn-prefetch','bn-cache_limit_mib','bn-debug','bn-logging','bn-test','bn-browse','bn-up','bn-search'])$(id).disabled=false;
    const form=$('bn-host').closest('form'),submit=form.querySelector('button[type="submit"]');submit.disabled=false;
    form.addEventListener('submit',e=>{e.preventDefault();run(()=>configureNetwork(readNetworkForm(),true));});
    $('bn-test').addEventListener('click',()=>run(async()=>{
        const config=readNetworkForm();
        await configureNetwork(config,false);
        if(!config.enabled)return;
        networkProgress('Checking connection','BNP2 server statistics',null);
        try{
            const r=await api('network-test');
            text('bn-connection','Connected · '+r.ms+' ms');
            text('bn-result','BNP2 connection: OK · '+r.ms+' ms · '+r.endpoint+'\n'+Object.entries(r.stats).map(([k,v])=>k+': '+v).join('\n'));
            networkProgress('Connection verified','Server statistics received',100);
        }catch(e){text('bn-connection','Unavailable');networkProgress('Connection failed','Server test failed',0);throw e;}
    }));
    $('bn-browse').addEventListener('click',()=>run(()=>configureNetwork(readNetworkForm(),true)));
    $('bn-up').addEventListener('click',()=>run(async()=>{
        const parts=$('bn-root').value.split('/');parts.pop();$('bn-root').value=parts.join('/');
        await configureNetwork(readNetworkForm(),true);
    }));
    $('bn-search').addEventListener('input',paintNetworkCatalogue);
    text('bn-connection',networkConfig.enabled?'Not tested':'Disabled');
    text('bn-operation-feedback','Set the trusted LAN IPv4 address or server name and check connection.');
    text('rc3-network-summary',networkConfig.enabled?'Not tested':'Network disabled');
    text('bn-folders','Use the source filter to select a server folder, or leave it blank for all.');
    text('bn-progress-file','No active scan.');
    text('bn-result','Network catalogue uses the existing BNP2 transport.');
    $("bn-logs").textContent="Read session diagnostics";$("bn-logs").disabled=false;
    $("bn-logs").addEventListener("click",()=>run(async()=>{
        const r=await api("network-diagnostics");
        const lines=r.events.map(e=>r.debug?e.event+" · generation "+e.generation+" · entries "+e.count:e.event);
        text("bn-result","Persistent log: "+(networkConfig.logging?r.log_state:"disabled")+"\n"+(lines.join("\n")||"No network session events."));
    }));
    const cacheStatus=async()=>{
        const s=await api('cache-status');
        text('bn-result',s.enabled?'Private cache used: '+s.used_bytes+' B · free: '+s.free_bytes+' B · write budget: '+s.remaining_writes+' B':'Private cache not configured');
    };
    const installed=async()=>{
        const home=await api('home-status'),app=await api('application-status');
        text('bn-installed-count','Unavailable on host');
        text('bn-installed','Native installed-title service: '+home.state+' · current reader: '+app.preview);
    };
    $('bn-installed-refresh').disabled=false;
    $('bn-installed-refresh').addEventListener('click',()=>run(installed));
    $('bn-preview-cache').disabled=false;$('bn-preview-cache').textContent='Check old cache size';
    $('bn-preview-cache').addEventListener('click',()=>run(async()=>{
        const s=await api('network-preview-old'),p=await api('network-preview-pending');
        text('bn-result','Superseded network maps: '+s.count+' · '+s.bytes+' B. Interrupted staging: '+p.count+' · '+p.bytes+' B. Current and legacy maps are retained.');
    }));
    $('bn-clear-old-cache').disabled=false;$('bn-clear-old-cache').textContent='Clear old cache';
    $('bn-clear-old-cache').addEventListener('click',()=>run(async()=>{
        const s=await api('network-preview-old'),p=await api('network-preview-pending');
        if(!s.count&&!p.count){text('bn-result','No reclaimable network maps or interrupted staging files.');return;}
        if(!confirm('Remove '+s.count+' superseded network maps and '+p.count+' interrupted staging files? Current maps, original sources and legacy maps are retained.'))return;
        await api('archive-close');
        const r=await api('network-clear-old'),q=await api('network-clear-pending');
        text('bn-result','Removed '+r.count+' superseded maps ('+r.bytes+' B) and '+q.count+' staging files ('+q.bytes+' B).');
        observedMode=null;await refreshStatus();
    }));
    text('bn-installed','Native installed-title service unavailable on host. Refresh to check current reader.');
    const hostMaintenance=node('div','panel');hostMaintenance.append(node('h3','','Host cache maintenance'));
    hostMaintenance.append(button('Check private cache usage',()=>run(cacheStatus)),button('Rebuild selected title SSD state',()=>run(async()=>{
        const s=await api('archive-title-cache-status');
        if(!s.available)throw Error('Select and prepare a title with a private SSD cache first');
        if(!confirm('Reset the selected title availability bits? Source files and write charges are retained.'))return;
        await api('archive-rebuild-state');text('bn-result','Selected title SSD state rebuilt.');await refreshStatus();
    })),button('Rebuild all title SSD states',()=>run(async()=>{
        if(!confirm('Reset all private title availability bits? Payload files, original sources and write charges are preserved.'))return;
        const s=await api('archive-rebuild-all-state');text('bn-result','Reset '+s.titles+' title states.');await refreshStatus();
    })),node('p','detail-muted','Host cache operations only. Native mount repair remains unavailable. Only tracked superseded network maps are reclaimed. Open a catalogue title in Banana Drive for per-title maintenance.'));
    $('bn-installed').after(hostMaintenance);
    $('bn-logging').title='Optional private host log: start with --network-log-root; limit 1 MiB.';
    const homeBox=$('bn-home-sourceguard');
    $('bn-home-title').replaceChildren(node('option','','Native Home service unavailable on host'));
    homeBox.replaceChildren(button('Refresh reader and Home status',()=>run(async()=>{
        const h=await api('home-status'),a=await api('application-status'),g=await api('guard-status'),s=await api('archive-switch-status');
        text('bn-result','Home: '+h.state+' · reader: '+a.preview+' · '+sourceGuardLabel(a,g,s));
    })),node('p','detail-muted','No native Home registration is claimed by this host.'));
    $('bn-repair').disabled=false;$('bn-repair').textContent='Recover reader sources';
    $('bn-repair').title='Guarded recovery of the prepared reader; not a native mount repair';
    $('bn-repair').addEventListener('click',()=>run(async()=>{
        const r=await api('network-recover');
        text('bn-result','Reader recovery: '+r.state+(r.mode?' · '+r.mode:''));
        await refreshStatus();
    }));
    for(const id of ['bn-notifications','bn-playgo']){
        $(id).disabled=true;$(id).title='Not connected in this host version';
    }
}
// Standard browser gamepad navigation; no native console commands.
function hostPadEdges(pad,previous){
    if(!pad||pad.connected===false||pad.mapping!=='standard')return {next:null,edges:[]};
    const keys=[0,1,4,5,12,13,14,15];
    const down=keys.map(i=>Boolean(pad.buttons[i]?.pressed));
    const next={index:pad.index,id:pad.id,down};
    if(!previous||previous.index!==next.index||previous.id!==next.id)return {next,edges:[]};
    return {next,edges:keys.filter((_,i)=>down[i]&&!previous.down[i])};
}
function hostPadVisible(el){
    const r=el.getBoundingClientRect();
    return !el.matches(':disabled,[aria-disabled="true"]')&&r.width>0&&r.height>0&&
        getComputedStyle(el).visibility==='visible';
}
function hostPadMove(direction){
    const modal=$('dialog-layer').classList.contains('open');
    const scope=modal?$('dialog-layer'):document;
    const controls=[...scope.querySelectorAll('button,input,select,textarea')].filter(hostPadVisible);
    if(!controls.length)return;
    const at=controls.indexOf(document.activeElement);
    const next=at<0?(direction>0?0:controls.length-1):(at+direction+controls.length)%controls.length;
    controls[next].focus({preventScroll:false});
}
function hostPadAction(key){
    const modal=$('dialog-layer').classList.contains('open');
    if(key===1){if(modal)closeProfile();return;}
    if(busy)return;
    if(key===0){
        const el=document.activeElement;
        if(el&&(!modal||$('dialog-layer').contains(el))&&
            el.matches('button,input[type="checkbox"],input[type="radio"]')&&hostPadVisible(el))el.click();
    }else if(key===12||key===14)hostPadMove(-1);
    else if(key===13||key===15)hostPadMove(1);
    else if(!modal&&(key===4||key===5)){
        const keys=Object.keys(views);
        const current=document.querySelector('.view.active')?.id.slice(5);
        const at=keys.indexOf(current);
        if(at>=0)openView(keys[(at+(key===5?1:keys.length-1))%keys.length]);
    }
}
function initHostGamepad(){
    if(typeof navigator.getGamepads!=='function'||typeof requestAnimationFrame!=='function')return;
    let previous=null,last=0;
    document.addEventListener('visibilitychange',()=>{previous=null;});
    window.addEventListener('blur',()=>{previous=null;});
    function tick(time){
        if(time-last>=95){
            last=time;
            try{
                if(document.visibilityState!=='visible'||!document.hasFocus())previous=null;
                else{
                    const pad=Array.from(navigator.getGamepads()).find(p=>p&&p.connected!==false&&p.mapping==='standard');
                    const state=hostPadEdges(pad,previous);previous=state.next;
                    if(state.edges.length)hostPadAction(state.edges[0]);
                }
            }catch(_){previous=null;}
        }
        requestAnimationFrame(tick);
    }
    requestAnimationFrame(tick);
}
function init(){
    // Disable original controls by default. Only explicitly implemented host
    // controls and navigation are activated; original runtime JS is never loaded.
    document.querySelectorAll('button,input,select,textarea').forEach(e=>e.disabled=true);
    document.querySelectorAll('[data-view]').forEach(e=>{if(Object.hasOwn(views,e.dataset.view)){e.disabled=false;e.addEventListener('click',()=>openView(e.dataset.view))}});
    for(const id of ['rescan','search','format-filter','dialog-close'])$(id).disabled=false;
    for(const [value,label] of [['zstd','ZSTD'],['lz4','LZ4']]){
        const opt=node('option','',label);opt.value=value;$('format-filter').append(opt);
    }
    $('rescan').addEventListener('click',()=>run(loadLibrary));$('search').addEventListener('input',renderLibrary);$('format-filter').addEventListener('change',renderLibrary);$('dialog-close').addEventListener('click',closeProfile);
    document.addEventListener('keydown',e=>{if(e.key==='Escape')closeProfile()});
    document.querySelectorAll('form').forEach(f=>f.addEventListener('submit',e=>e.preventDefault()));
    document.querySelectorAll('a[href^="/"]').forEach(a=>{a.removeAttribute('href');a.setAttribute('aria-disabled','true')});
    const hostNotice=node('p','detail-muted','Portable host: configured local archive operations and generated data. Console mounting is unavailable.');$('hero-description').after(hostNotice);
    text('bn-installed-count','Unavailable');const slotTitle=$('slot-card')?.querySelector('h2');if(slotTitle)slotTitle.textContent='Console slot unavailable on Linux.';
    $('check-home-journal').disabled=false;
    $('check-home-journal').addEventListener('click',()=>run(async()=>{
        const state=await api('home-status');
        const app=await api('application-status');
        const guard=await api('guard-status');
        const sourceSwitch=await api('archive-switch-status');
        text('home-journal-result','Home service: '+state.state+' · ownership: '+state.ownership+
            ' · native journal unavailable · read session: '+app.preview+
            ' · '+sourceGuardLabel(app,guard,sourceSwitch));
    }));
    text('home-journal-result','Console journal unavailable.');text('module-count','6 host components');
    // Preserve the RC8 reference HTML; adapt obsolete runtime descriptions
    // only in the new shell. A codec is not a separately loaded module.
    const modulesHeading=$('view-modules')?.querySelector('.heading p');
    if(modulesHeading)modulesHeading.textContent='Shared Monkey Engine components and optional diagnostics. Native platform services are reported separately.';
    const bundled=$('module-count')?.closest('.metric')?.querySelector('p');
    if(bundled)bundled.textContent='One shared engine and system, not a second AMPR runtime.';
    for(const id of ['ampr-count','inject-count']){
        const metric=$(id)?.closest('.metric');
        if(metric)metric.hidden=true;
    }
    const systemModules=$('system-modules')?.nextElementSibling;
    if(systemModules)systemModules.textContent='Shared engine, system and optional diagnostics';
    const toolsPanel=$('monkey-system-tools')?.closest('.panel');
    if(toolsPanel){
        const heading=toolsPanel.querySelector('h2'),description=toolsPanel.querySelector('p');
        if(heading)heading.textContent='Monkey System tools';
        if(description)description.textContent='Shared maintenance, reader lifecycle and diagnostics. Native services require a supported platform adapter.';
    }
    const modules=$('module-list');modules.replaceChildren();for(const name of ['Local ZSTD reader','Bounded RAM cache','Persistent local workers','Multipart source','Library inventory','Format header probe']){const m=node('div','module');const body=node('div','module-body');body.append(node('b','',name),node('small','','Portable host component'));m.append(node('div','module-avatar','✓'),body,node('span','module-tag','Available'));modules.append(m)}
    const about=$('view-about');const notice=node('div','message-box','Historical RC8 credits and architecture below describe RC8, not the capabilities of this Linux host lab.');about.prepend(notice);
    makeAdvanced();initNetwork();initHostGamepad();run(async()=>{
        await api('scan-depth',{depth:Number($('host-scan-depth').value)});
        const saved=await api('network-status');
        if(saved.settings_state==='saved'){
            for(const k of Object.keys(networkConfig))networkConfig[k]=saved[k];
            fillNetworkForm();
        }
        if(networkConfig.enabled||saved.settings_state==='saved')await configureNetwork(networkConfig,false);else await loadLibrary();
    });
}
init();
