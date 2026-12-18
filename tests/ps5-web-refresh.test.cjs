// SPDX-License-Identifier: GPL-3.0-or-later
// Exercise the actual embedded PS5 page with repeated requests, using a small
// DOM/API stand-in (no console, no native services, no network).
const assert=require('node:assert/strict');
const fs=require('node:fs'),path=require('node:path'),vm=require('node:vm');
const base=path.join(__dirname,'../platform/ps5');
const js=fs.readFileSync(path.join(base,'network_page.js'),'utf8');
const html=fs.readFileSync(path.join(base,'network_page.html'),'utf8');
class Element{
    constructor(tag){this.tag=tag;this.children=[];this.dataset={};this.value='';this.checked=false;this.hidden=false;
        this.className='';this.attributes={};this.classList={toggle(){},add(){},remove(){}};this._text='';}
    set textContent(value){this._text=String(value);this.children=[];}
    get textContent(){return this._text+this.children.map(c=>c.textContent).join('');}
    get options(){return this.children.filter(c=>c.tag==='option');}
    append(...children){for(const c of children){c.parent=this;this.children.push(c);}}
    prepend(child){child.parent=this;this.children.unshift(child);}
    replaceChildren(...children){this.textContent='';this.append(...children);}
    remove(){if(this.parent)this.parent.children=this.parent.children.filter(c=>c!==this);}
    setAttribute(k,v){this.attributes[k]=String(v);}
    removeAttribute(k){delete this.attributes[k];}
    querySelector(selector){
        const matches=e=>selector==='button[type=submit]'?e.tag==='button'&&e.type==='submit':
            selector.startsWith('.')?e.className.split(' ').includes(selector.slice(1)):e.tag===selector;
        for(const c of this.children){if(matches(c))return c;const hit=c.querySelector(selector);if(hit)return hit;}
        return null;
    }
}
const elements=new Map();
for(const m of html.matchAll(/<([a-z][a-z0-9-]*)\b([^>]*\bid="([^"]+)"[^>]*)>/gi)){
    const el=new Element(m[1].toLowerCase());el.id=m[3];
    el.type=m[2].match(/\btype="([^"]+)"/)?.[1]||'';
    elements.set(el.id,el);
}
const get=id=>elements.get(id)||null;
get('format-filter').value='all';
const submit=new Element('button');submit.type='submit';get('bn-form').append(submit);
const document={getElementById:get,createElement:t=>new Element(t),querySelectorAll:()=>[]};
const childTexts=id=>get(id).children.map(c=>c.textContent);
const findButton=(root,label)=>{
    if(root.tag==='button'&&root.textContent===label)return root;
    for(const c of root.children){const found=findButton(c,label);if(found)return found;}
    return null;
};
const game=(ordinal,id,name)=>({ordinal,title_id:id,title_name:name,name,path:name+'/index',format:'Zstd'});
let savedProfile={engine_flags:'1111000',playgo:true,ssd_learning:false};
let cat={available:true,generation:1,root:'',folders:['A','B'],games:[game(0,'PPSA12345','A'),game(1,'PPSA54321','B')]};
let local={available:true,generation:1,items:[{source:'local',source_key:'usb/A',name:'A local',title_id:'PPSA12345',format:'Folder'}]};
let settings={enabled:true,host:'192.168.1.2',port:18766,root:'',scan_depth:5,timeout_sec:10,cache_limit_mib:1024,
    debug:false,logging:true,notifications:true,playgo:true,workers:2,ram_mib:64,prefetch:true,reconnect:true};
let mountedRequests=0,exportFollow=false,exportRegistrations=0;
let loseCloseReply=false,closeCalls=0,loseOpenReply=false,reader=null,readerGeneration=0;const readerRequests=[];
let externalLaunch=null,followUp=null;
let pausedRecovery=false,installation=null,unreachable=false;
let logNumber=0,inspectNumber=0,engineRequests=0,stopAvailable=true,stopRequests=0,standardAvailable=false,installRequests=0,launchRequests=0,installAttempts=0,launchAttempts=0,networkLaunchAttempts=0,stages=[];
let remoteUnavailable=false,remoteCalls=0;
const fetch=async(url,options)=>{
    const op=url.split('/').pop();let data;
    if(['test','browse'].includes(op)){
        remoteCalls++;
        if(remoteUnavailable)throw Error('server offline');
    }
    switch(op){
    case 'capabilities':data={follow_installation:true,runtime_log:true,directory_registration:true,home_diagnostics:true,management_stop:true,standard_install_request:true,standard_launch_request:true,stage_metadata:true,read_map_maintenance:true,rebuild_cache:true,reader_recovery:true,reader_installed_launch:true,title_preparation:true,title_reader:true,reader_directory:true,reader_sample:true,socket_sample:true,dual_reader:true,direct_reader:true};break;
    case 'settings':
        if(options.method==='POST')Object.assign(settings,JSON.parse(options.body));
        data={...settings};break;
    case 'browse':cat={...cat,generation:cat.generation+1};data=cat;break;
    case 'catalogue':data=cat;break;
    case 'library':data=local;break;
    case 'installed':data={available:true,message:'Observed',checked:2,total_candidates:2,unknown:0,absent:0,
        games:[{title_id:'PPSA12345',title_name:'A',installation:'present',network_candidates:1}]};break;
    case 'engine-status':engineRequests++;if(unreachable)throw Error('offline');data={follow_up:followUp,installation,external_launch:externalLaunch,active_workers:2,environment:'Test controller',generation:cat.generation,
        network_sources:cat.games.length,maintenance_paused:true,preview_open:!stopAvailable,management_stop_available:stopAvailable,standard_actions_available:standardAvailable,install_recovery_ready:true,mounted_title:reader};break;
    case 'prepare-title':{
        const v=JSON.parse(options.body);assert.equal(v.confirm,'prepare-title');assert.equal(reader,null);
        const row=v.source==='local'?local.items.find(x=>x.source_key===v.source_key):cat.games.find(x=>x.path===v.path&&x.ordinal===v.ordinal);
        assert.equal(v.generation,v.source==='local'?local.generation:cat.generation);
        if(v.source==='dual'){
            assert.equal(v.local_generation,local.generation);
            assert.equal(v.source_key,local.items[0].source_key);
        }
        data={prepared:true,reader_open:false,verified_read_map_ready:true,dual:v.source==='dual',title_id:row.title_id,
            map_reused:v.source!=='local',files:5,blocks:7};break;
    }
    case 'package-copy':{
        const v=JSON.parse(options.body);assert.equal(v.path,'Packages/Demo.FPKG');assert.equal(v.generation,50);
        data={offset:0,size:100,ticket:'job',complete:false};break;
    }
    case 'package-next':{
        assert.deepEqual(JSON.parse(options.body),{ticket:'job',offset:0});
        const key='/data/package-inbox/test/Demo.fpkg';
        local={available:true,generation:9,items:[{source:'local',source_key:key,title_id:'PPSA12345',format:'Package',header_readable:true,header:'CNT',bytes:100}]};
        data={complete:true,source_key:key,title_id:'PPSA12345',size:100,installation_requested:false};break;
    }
    case 'check-package':{
        const v=JSON.parse(options.body);
        const remote=v.source==='network';
        const row=remote?cat.games.find(x=>x.path===v.source_key):local.items.find(x=>x.source_key===v.source_key);
        assert.equal(v.generation,remote?cat.generation:local.generation);
        assert.equal(row.title_id,v.title_id);
        data={metadata_checked:true,title_id:v.title_id,header:'CNT',source:v.source,bytes:'100'};break;
    }
    case 'reader-open':{
        const v=JSON.parse(options.body);assert.equal(v.confirm,'open-title-reader');assert.equal(reader,null);
        const localRead=v.source==='local'||v.source==='local-direct';
        const row=localRead?local.items.find(x=>x.source_key===v.source_key&&x.packed_archive):
            cat.games.find(x=>x.path===v.path&&x.ordinal===v.ordinal);
        assert(row);assert.equal(v.generation,localRead?local.generation:cat.generation);
        reader={source:v.source,title_id:row.title_id,source_key:v.source_key??v.path,path:v.path,ordinal:v.ordinal,
            reader_open:true,reader_generation:++readerGeneration,files:4,local_reader_socket:true,native_mount:false};
        if(v.source==='local-direct'){
            reader.source='local';reader.direct_reader=true;reader.map_reused=true;
        }
        if(v.source==='dual'){
            assert.equal(v.local_generation,local.generation);
            assert.equal(v.source_key,local.items[0].source_key);
            reader.source='network';reader.local_replica=v.source_key;reader.copy_mode='Dual';
        }
        readerRequests.push(v);
        if(loseOpenReply){loseOpenReply=false;throw Error('Lost open reply');}
        data={mounted_title:reader,reader_open:true};break;
    }
    case 'reader-directory':{
        const v=JSON.parse(options.body);assert.equal(v.reader_generation,reader.reader_generation);
        data={reader_generation:v.reader_generation,path:v.path,next:null,entries:[]};
        if(!v.path)data.entries=[{name:'data',directory:true}];
        else{
            assert.equal(v.path,'data');
            if(!v.after){data.next='a';data.entries=[{name:'a',directory:false,bytes:'9007199254740993'}];}
            else{assert.equal(v.after,'a');data.entries=[{name:'b',directory:false,bytes:'17'}];}
        }
        break;
    }
    case 'socket-sample':
    case 'reader-sample':{
        assert.deepEqual(JSON.parse(options.body),{reader_generation:reader.reader_generation,path:'data/a'});
        data={reader_generation:reader.reader_generation,path:'data/a',via_socket:op==='socket-sample',sample_bytes:196608,windows:3,elapsed_us:2125,
            blocks:{local_reads:2,lan_reads:1,ssd_hits:3,decoded_ram_hits:1,packed_ram_hits:0}};
        break;
    }
    case 'check-home-reader':{
        assert.deepEqual(JSON.parse(options.body),{reader_generation:reader.reader_generation});
        data={reader_generation:reader.reader_generation,title_id:reader.title_id,metadata_matched:true,
            mount_environment:{fuse:null,fuse_device:false,unionfs:true},boot_sample_read:true,native_provider_available:false,native_mount:false,launch_requested:false};
        break;
    }
    case 'launch-installed-copy':{
        assert.deepEqual(JSON.parse(options.body),{reader_generation:reader.reader_generation,
            title_id:reader.title_id,confirm:'close-reader-and-launch-installed-copy'});
        externalLaunch={generation:22,title_id:reader.title_id,outcome:'Accepted'};
        reader=null;throw Error('Dropped installed launch reply');
    }
    case 'mount-and-launch':{
        assert.deepEqual(JSON.parse(options.body),{reader_generation:reader.reader_generation,title_id:reader.title_id,confirm:'mount-and-launch-prepared'});
        mountedRequests++;
        reader={...reader,attachment_state:'Confirmed',native_mount:true,home_state:'LaunchRequested',
            mounted_run:{launch_generation:45,release:'InUse'}};
        throw Error('Lost launch response');
    }
    case 'unmount-home':{
        assert.deepEqual(JSON.parse(options.body),{reader_generation:reader.reader_generation,confirm:'unmount-keep-reader'});
        reader={...reader,attachment_state:null,native_mount:false,home_ready:false,home_state:'Unregistered'};
        throw Error('Lost unmount response');
    }
    case 'title-export':
        assert.deepEqual(JSON.parse(options.body),{reader_generation:reader.reader_generation,confirm:exportFollow?'export-register-and-launch':'export-full-title'});
        data={scanning:true,step:0,ticket:'one',complete:false};break;
    case 'export-next':
        assert.deepEqual(JSON.parse(options.body),{step:0,ticket:'one'});
        data={complete:true,title_id:reader.title_id,reader_generation:reader.reader_generation,source_key:(exportFollow?'/new/':'/out/')+reader.title_id,bytes:1024};
        local.items.push({source:'local',format:'Folder',source_key:data.source_key,title_id:reader.title_id,name:'Exported',directory_ready:true});
        break;
    case 'reader-close':{
        closeCalls++;
        const v=JSON.parse(options.body);assert.deepEqual(v,{reader_generation:reader.reader_generation,confirm:'close-title-reader'});
        reader=null;if(loseCloseReply){loseCloseReply=false;throw Error("Lost close reply");}data={closed:true,reader_open:false};break;
    }
    case 'recover-reader':
        assert.equal(JSON.parse(options.body).reader_generation,reader.reader_generation);
        pausedRecovery=JSON.parse(options.body).pause===true;
        data={queued:false,recovery:{state:pausedRecovery?'paused':'healthy'}};break;
    case 'runtime-log':
        data={mounted_title:reader,paused:pausedRecovery,recovery:{state:pausedRecovery?'paused':'healthy'},automatic:true,events:[],
            sources:reader?.source==='network'?{available:2,volumes:2,missing_copies:0}:null};break;
    case 'title-profile':{
        const v=JSON.parse(options.body);assert.equal(v.title_id,'PPSA12345');
        if(v.action==='save')savedProfile=v;
        data=savedProfile;break;
    }
    case 'read-map':{
        const v=JSON.parse(options.body);assert.equal(v.generation,v.source==='local'?local.generation:cat.generation);stages.push(v);
        data={verified_read_map_ready:true,volumes:1,blocks:12,launch_ready:false,rebuilt:v.force};break;
    }
    case 'home-status':data={installation:'NotInstallingPresent',standard_launch_available:standardAvailable};break;
    case 'cancel-follow-up':{
        assert.deepEqual(JSON.parse(options.body),{title_id:'PPSA12345',installation_generation:20,confirm:'cancel-launch-only'});
        followUp={...followUp,pending:false,phase:'Cancelled'};data={follow_up:followUp};break;
    }
    case 'mount-folder':
        if(JSON.parse(options.body).source_key==='/out/PPSA12345'){
            assert.equal(reader,null);
            assert.deepEqual(JSON.parse(options.body),{title_id:'PPSA12345',generation:local.generation,source_key:'/out/PPSA12345',confirm:'mount-read-only'});
        }else assert.deepEqual(JSON.parse(options.body),{title_id:'PPSA12345',generation:3,source_key:'/data/sample/PPSA12345',confirm:'mount-read-only'});
        data={folder_view:{ticket:'fixture',title_id:'PPSA12345',confirmed:true,read_only:true,target:'/private/folder-view-v1'}};break;
    case 'unmount-folder':
        assert.deepEqual(JSON.parse(options.body),{ticket:'fixture',confirm:'unmount-read-only'});
        data={folder_view:null};break;
    case 'register-folder':{
        if(exportFollow){
            assert.equal(reader,null);
            assert.deepEqual(JSON.parse(options.body),{title_id:'PPSA12345',generation:local.generation,source_key:'/new/PPSA12345',confirm:'register-folder-and-launch'});
            exportRegistrations++;
            data={accepted:true,installation_generation:34,presence_confirmed:true,follow_up:{title_id:'PPSA12345',installation_generation:34,pending:true,phase:'Installing'}};
            break;
        }
        if(JSON.parse(options.body).confirm==='register-folder-and-launch'){
            assert.deepEqual(JSON.parse(options.body),{title_id:'PPSA12345',generation:3,source_key:'/data/sample/PPSA12345',confirm:'register-folder-and-launch'});
            installation={title_id:'PPSA12345',generation:20,settled:true,evidence:'NotInstallingPresent'};
            followUp={title_id:'PPSA12345',installation_generation:20,phase:'Installing',pending:true};
            data={accepted:true,installation_generation:20,presence_confirmed:true,follow_up:followUp};break;
        }
        assert.deepEqual(JSON.parse(options.body),{title_id:'PPSA12345',generation:3,source_key:'/data/sample/PPSA12345',confirm:'register-local-folder'});
        data={accepted:true,installation_generation:19,presence_confirmed:true};break;
    }
    case 'install':assert.deepEqual(JSON.parse(options.body),{title_id:'PPSA12345',source_key:'usb/sample.pkg',generation:2,confirm:'install-selected-package'});installAttempts++;
        if(!standardAvailable)return {ok:false,status:409,json:async()=>({error:'confirmed idle and installation recovery required'})};
        installRequests++;data={accepted:true,installation_generation:17,state:'request-accepted'};break;
    case 'launch':{
        const v=JSON.parse(options.body);
        if(v.source==='network'){
            assert.deepEqual(v,{title_id:'PPSA54321',source:'network',generation:cat.generation,confirm:'launch-installed-title'});networkLaunchAttempts++;
        }else{
            assert.deepEqual(v,{title_id:'PPSA12345',source:'local',generation:2,confirm:'launch-installed-title'});launchAttempts++;
        }
        if(!standardAvailable)return {ok:false,status:409,json:async()=>({error:'confirmed idle required for installed-title launch'})};
        launchRequests++;data={accepted:true,launch_generation:7,state:'request-accepted'};break;
    }
    case 'management-stop':assert.equal(options.method,'POST');assert.deepEqual(JSON.parse(options.body),{confirm:'stop-management'});stopRequests++;data={accepted:true,state:'stopping'};break;
    case 'source-status':data={maintenance_blocked:true,server_assistance_enabled:false,advice_pending:0};break;
    case 'local-roots':data={allowed_roots:['/mnt/usb0'],roots:['/mnt/usb0'],editable:false};break;
    case 'learning-status':data={persistent_network_profile:false,report:{reads:0},
        usage:{frequent:[{block:9,requests:7,likely_next:2}],cache_candidates:[{block:9,local_slow:0,lan_slow:3}]}};break;
    case 'engine-limits':data={memory_bytes:67108864};break;
    case 'plugin-files':data={available:true,files:[]};break;
    case 'modules':data={plugin_storage:{directory:'/data/monkey-management-v1/plugins',status:'ready',slots:6},components:[{name:'Zstd',status:'Compiled'},{name:'BNP2',status:'Connected'}]};break;
    case 'logs':data={log:'log '+(++logNumber)};break;
    case 'component-files':data={inspection:++inspectNumber};break;
    default:throw Error('Unexpected mocked route '+op);
    }
    return {ok:true,json:async()=>structuredClone(data)};
};
const ctx=vm.createContext({document,fetch,confirm:()=>true});
vm.runInContext(js,ctx);
const evalPage=code=>vm.runInContext(code,ctx);
async function test(){
    // Wait for the real page's automatic bootstrap to finish.
    for(let i=0;i<20&&evalPage('busy');i++)await new Promise(setImmediate);
    assert.equal(evalPage('busy'),false);assert.equal(evalPage('ready'),true);
    assert.equal(get('platform-badge').textContent,'Monkey Engine');
    assert.deepEqual(childTexts('bn-folders'),['All advertised sources','A','B']);
    assert.equal(get('game-grid').children.length,2);
    assert.equal(evalPage("storageClass({source:'local',source_key:'/mnt/usb0/games/a'})"),'usb');
    assert.equal(evalPage("storageClass({source:'local',source_key:'/mnt/usb0-copy/games'})"),'other');
    assert.equal(evalPage("storageClass({source:'local',source_key:'/user/data/sample'})"),'ssd');
    get('format-filter').value='installed';await get('format-filter').onchange();
    assert.equal(get('game-grid').children.length,1);
    assert.equal(get('bn-installed-count').textContent,'1');
    get('format-filter').value='all';get('format-filter').onchange();
    get('bn-search').value='PPSA54321';get('bn-search').oninput();
    await get('bn-verify-list').onclick();
    assert.equal(stages.length,1);assert.equal(stages[0].path,'B/index');
    get('bn-search').value='';get('bn-search').oninput();
    const batch=get('bn-rebuild-list').onclick();get('bn-cancel-batch').onclick();await batch;
    assert.equal(stages.length,2);assert.equal(stages[1].force,true);
    assert.match(get('bn-progress-title').textContent,/Stopped/);stages=[];
    // Repeated manual browse and rescan must not append old folders or cards.
    for(let i=0;i<5;i++){
        await evalPage('scan()');
        assert.deepEqual(childTexts('bn-folders'),['All advertised sources','A','B']);
        assert.equal(get('bn-games').children.length,2);
        assert.equal(get('game-grid').children.length,2);
        assert.equal(get('bn-home-title').children.length,3);
    }
    // A changed snapshot replaces the items; repeated paths remain one control.
    cat={...cat,folders:['B','C','C',''],games:[game(0,'PPSA54321','B')]};
    await evalPage('refreshCatalogue()');
    assert.deepEqual(childTexts('bn-folders'),['All advertised sources','B','C']);
    assert.equal(get('bn-games').children.length,1);
    assert.equal(get('game-grid').children.length,2); // local A still exists
    await evalPage('installed()');const installedCount=get('bn-installed').children.length;
    await evalPage('installed()');assert.equal(get('bn-installed').children.length,installedCount);
    // Advanced and system diagnostics are replaced rather than appended.
    await evalPage('refreshEngine()');
    const adv=get('kraken-engine-settings'),sys=get('monkey-system-tools');
    assert.match(adv.textContent,/Block 9 · 7 requests · likely next 2/);
    assert.match(adv.textContent,/Block 9 · slow reads · local 0 · LAN 3/);
    const advCount=adv.children.length,sysCount=sys.children.length;
    const readLog=findButton(sys,'Read management log');
    assert(readLog);
    await readLog.onclick();await readLog.onclick();await readLog.onclick();
    assert.equal(sys.children.length,sysCount);
    assert.match(sys.children.at(-1).textContent,/log 3/);
    await evalPage('refreshEngine()');
    assert.equal(adv.children.length,advCount);assert.equal(sys.children.length,sysCount);
    // Rescan while viewing System refreshes the engine once, not twice.
    evalPage("openView('system',false)");
    const before=engineRequests;
    await get('rescan').onclick();
    assert.equal(engineRequests,before+1);
    assert.deepEqual(childTexts('bn-folders'),['All advertised sources','B','C']);
    // Modules and repeated component inspections have stable rows.
    await evalPage('refreshModules()');const mod=get('module-list'),modCount=mod.children.length;
    const plugins=findButton(mod,'Inspect plugin files');
    assert.match(mod.textContent,/SSD plugins · 6 slots/);
    await plugins.onclick();await plugins.onclick();
    assert.equal(plugins.parent.children.filter(c=>c.tag==='pre').length,1);
    assert.match(plugins.parent.textContent,/No plugins installed/);
    const inspector=findButton(mod,'Inspect component files');
    assert(inspector);
    await inspector.onclick();await inspector.onclick();
    assert.equal(inspector.parent.children.filter(c=>c.tag==='pre').length,1);
    assert.match(inspector.parent.querySelector('pre').textContent,/"inspection": 2/);
    await evalPage('refreshModules()');assert.equal(mod.children.length,modCount);
    // Library/Network/About navigation doesn't append cards or diagnostic rows.
    for(const view of ['library','drive','about','library']){
        evalPage("openView("+JSON.stringify(view)+",false)");
        await evalPage('refreshPage()');
        assert.equal(get('game-grid').children.length,2);
        assert.deepEqual(childTexts('bn-folders'),['All advertised sources','B','C']);
    }
    // Verify and Rebuild both address the same real preparation operation.
    const verify=findButton(get('bn-games'),'Verify read map'),rebuild=findButton(get('bn-games'),'Rebuild read map');
    assert(verify&&!verify.disabled&&rebuild&&!rebuild.disabled);
    await verify.onclick();await rebuild.onclick();
    assert.equal(stages.length,2);assert.equal(stages[0].force,false);assert.equal(stages[1].force,true);
    assert.equal(stages[0].path,stages[1].path);
    // Whole-title reader controls use one live generation across both views.
    await findButton(get('bn-games'),'Prepare title').onclick();
    assert.match(get('bn-operation-feedback').textContent,/Read map reused/);assert.equal(reader,null);
    const openNetwork=findButton(get('bn-games'),'Open title reader');assert(openNetwork&&!openNetwork.disabled);
    await openNetwork.onclick();assert.equal(reader.source,'network');assert.equal(get('active-title-reader').hidden,false);
    assert(findButton(get('bn-games'),'Close title reader'));
    assert.equal(get('bn-repair').disabled,false);
    assert.equal(get('bn-verify-list').disabled,true);
    await get('bn-pause-recovery').onclick();
    assert.equal(pausedRecovery,true);assert.match(get('bn-source-health').textContent,/Paused/);
    await get('bn-repair').onclick();
    assert.equal(pausedRecovery,false);
    assert.match(get('bn-source-health').textContent,/2 \/ 2 volumes available/);
    assert.match(get('bn-progress-title').textContent,/No missing copies/);
    await get('bn-runtime-log').onclick();assert.match(get('bn-result').textContent,/events/);
    await evalPage('refreshEngine()');assert.equal(get('active-title-reader').hidden,false);
    await get('close-title-reader').onclick();assert.equal(reader,null);assert.equal(get('active-title-reader').hidden,true);
    local={...local,generation:2,items:[{...local.items[0],format:'Zstd',packed_archive:true}]};
    await evalPage('refreshLibrary()');evalPage("chooseGroup('PPSA12345')");
    for(const enabled of [true,false]){
        const root=get('source-details');
        await findButton(root,'Game settings').onclick();
        const form=root.querySelector('.shared-title-profile');
        const toggle=form.children.find(e=>e.textContent.startsWith('SSD Learning ')).querySelector('input');
        assert.equal(toggle.checked,!enabled);
        toggle.checked=enabled;toggle.onchange();
        await findButton(form,'Save profile').onclick();
        assert.equal(savedProfile.ssd_learning,enabled);
        assert.equal(savedProfile.engine_flags,'1111000');assert.equal(savedProfile.playgo,true);
    }
    await findButton(get('source-details'),'Verify read map').onclick();
    assert.equal(stages.at(-1).source,'local');assert.equal(stages.at(-1).force,false);
    await findButton(get('source-details'),'Prepare title').onclick();
    assert.match(get('bn-operation-feedback').textContent,/Read map created/);assert.equal(reader,null);
    const openLocal=findButton(get('source-details'),'Open title reader');assert(openLocal&&!openLocal.disabled);
    loseOpenReply=true;
    await openLocal.onclick();assert.equal(reader.source,'local');
    assert.match(get('bn-result').textContent,/Lost open reply/);
    assert.match(get('active-reader-status').textContent,/Local reader socket ready · Generation [0-9]+ · Native archive attachment unavailable/);
    assert.equal(get('active-title-reader').hidden,false);
    assert.equal(get('bn-repair').disabled,true);
    assert(findButton(get('bn-games'),'Open title reader').disabled);
    await get('close-title-reader').onclick();assert.equal(reader,null);assert.equal(readerRequests.length,2);
    await findButton(get('source-details'),'Open without disk cache').onclick();
    assert.equal(readerRequests.at(-1).source,'local-direct');
    assert.match(get('active-reader-status').textContent,/Direct read.*Read map reused/);
    await get('close-title-reader').onclick();assert.equal(reader,null);
    local={...local,generation:4,items:[{...local.items[0],title_id:'PPSA54321'}]};
    await evalPage('refreshLibrary()');evalPage("chooseGroup('PPSA54321')");
    await findButton(get('source-details'),'Prepare DUAL · B/index').onclick();
    assert.match(get('bn-operation-feedback').textContent,/DUAL · Read map reused/);assert.equal(reader,null);
    const dual=findButton(get('source-details'),'Open DUAL · B/index');
    assert(dual&&!dual.disabled);await dual.onclick();
    assert.equal(readerRequests.at(-1).source,'dual');
    assert.match(get('active-reader-status').textContent,/Dual/);
    await get('close-title-reader').onclick();assert.equal(reader,null);
    // Network cards use the supported installed-title endpoint, not an inert
    // "Install to Home" button. A server rejection remains authoritative.
    const networkLaunch=findButton(get('bn-games'),'Launch installed title');
    assert(networkLaunch&&!networkLaunch.disabled);
    await networkLaunch.onclick();assert.equal(networkLaunchAttempts,1);
    assert.match(get('bn-result').textContent,/confirmed idle required/);
    // Unavailable/disabled catalogue clears old network folders and entries.
    cat={available:false,generation:cat.generation+1,games:[],folders:[]};
    await evalPage('refreshCatalogue()');
    assert.equal(get('bn-folders').children.length,0);
    assert.equal(get('game-grid').children.length,1);
    // A cached false/unknown status must not permanently prevent a supported
    // request. The server independently checks current selection and activity.
    local={available:true,generation:2,items:[{source:'local',source_key:'usb/sample.pkg',name:'Sample',title_id:'PPSA12345',format:'Package',header_readable:true}]};
    await evalPage('refreshLibrary()');evalPage("chooseGroup('PPSA12345')");
    const details=get('source-details');
    const install=findButton(details,'Install local package'),launch=findButton(details,'Launch installed title');
    assert(findButton(details,'Install and launch'));
    assert(install&&launch);assert(!install.disabled&&!launch.disabled);
    await install.onclick();assert.equal(installAttempts,1);assert.equal(installRequests,0);
    assert.match(get('bn-result').textContent,/confirmed idle and installation recovery required/);
    // System becomes idle after the last UI refresh; no manual diagnostics needed.
    standardAvailable=true;
    await install.onclick();assert.equal(installAttempts,2);assert.equal(installRequests,1);
    assert.match(get('bn-result').textContent,/request-accepted/);
    assert.match(details.textContent,/Waiting for PS5 installation evidence/);
    assert(install.disabled&&launch.disabled);
    await install.onclick();await launch.onclick();assert.equal(installAttempts,2);assert.equal(launchAttempts,0);
    unreachable=true;await evalPage('pollInstallation()');unreachable=false;
    assert.match(details.textContent,/Retrying without resubmitting/);
    installation={title_id:'PPSA12345',generation:17,request_accepted:true,settled:false,evidence:'Installing { raw_progress: Some(5) }'};
    await evalPage('pollInstallation()');assert.match(details.textContent,/Installing on PS5/);
    installation.evidence='NotInstallingPresent';
    await evalPage('pollInstallation()');assert.match(details.textContent,/still unconfirmed/);
    installation.settled=true;
    await evalPage('pollInstallation()');assert.match(details.textContent,/confirms installed presence/);
    assert.equal(installRequests,1);
    assert(!findButton(details,'Launch installed title').disabled);
    standardAvailable=false;
    await launch.onclick();assert.equal(launchAttempts,1);assert.equal(launchRequests,0);
    assert.match(get('bn-result').textContent,/confirmed idle required/);
    standardAvailable=true;
    await launch.onclick();assert.equal(launchAttempts,2);assert.equal(launchRequests,1);
    assert.match(get('bn-result').textContent,/request-accepted/);
    standardAvailable=false;
    assert.equal(evalPage('launchJob.generation'),7);
    assert(findButton(details,'Install local package').disabled);
    for(const [outcome,label] of [['Accepted','waiting for start'],['Started','Start observed'],['Finished','Application exited']]){
        externalLaunch={title_id:'PPSA12345',generation:7,outcome};
        await evalPage('pollLaunch()');
        assert(details.textContent.includes(label));
        assert.equal(findButton(details,'Launch installed title').disabled,outcome!=='Finished');
        await evalPage('refreshEngine()');
        assert(get('engine-note').textContent.includes(label));
    }
    externalLaunch=null;
    evalPage("trackInstallation('PPSA12345',{accepted:true,installation_generation:18})");
    await evalPage('pollInstallation()');
    assert.match(details.textContent,/tracking changed/);
    assert.doesNotMatch(details.textContent,/confirms installed presence/);
    installation=null;
    local={available:true,generation:3,items:[{source:'local',source_key:'usb/example.FPKG',name:'Unknown',format:'Package',header_readable:false}]};
    await evalPage('refreshLibrary()');evalPage("selectSource(localItems[0])");
    assert.match(details.textContent,/FPKG · Package header unreadable/);
    assert(evalPage("matchesSource(localItems[0],'fpkg-only')"));
    assert(!evalPage("matchesSource(localItems[0],'pkg-only')"));
    assert(evalPage("matchesSource(localItems[0],'pkg')"));
    assert.match(evalPage("installationText({settled:true,evidence:'NotInstallingAbsent'})"),/title is absent/);
    assert(!findButton(details,'Install local package'));
    local={available:true,generation:3,items:[{source:'local',source_key:'/data/sample/PPSA12345',title_id:'PPSA12345',
        name:'Sample',format:'Folder',directory_ready:true}]};
    await evalPage('refreshLibrary()');evalPage("selectSource(localItems[0])");
    evalPage('caps.folder_mount=true;renderLibrary()');
    await findButton(details,'Mount folder read-only').onclick();
    assert.match(details.textContent,/Read-only folder mounted/);
    assert(!findButton(details,'Register folder on Home'));
    await findButton(details,'Unmount folder').onclick();
    const register=findButton(details,'Register folder on Home');assert(register);
    await register.onclick();assert.match(details.textContent,/confirms installed presence/);
    const combined=findButton(details,'Register and launch');
    assert(combined&&!combined.disabled);
    await combined.onclick();
    assert.equal(get('home-workflow').hidden,false);
    assert(register.disabled&&combined.disabled);
    assert.match(get('home-workflow-status').textContent,/Waiting for confirmed/);
    unreachable=true;await evalPage('pollWorkflow()');unreachable=false;
    assert.match(get('home-workflow-status').textContent,/Connection lost/);
    followUp={...followUp,phase:'Countdown',seconds:4};
    await evalPage('refreshEngine()');
    assert.match(get('home-workflow-status').textContent,/Launch in 4 s/);
    await get('cancel-follow-up').onclick();
    assert.equal(get('cancel-follow-up').hidden,true);
    assert.match(get('home-workflow-status').textContent,/Launch cancelled/);
    assert.equal(installation.settled,true);
    const beforeLaunch=launchAttempts;
    followUp={...followUp,pending:true,phase:'Countdown',seconds:1};
    await evalPage('refreshEngine()');
    followUp={...followUp,pending:false,phase:'Submitted',launch_generation:21};
    externalLaunch={title_id:'PPSA12345',generation:21,outcome:'Accepted'};
    await evalPage('pollWorkflow()');
    assert.match(get('home-workflow-status').textContent,/waiting for start/);
    unreachable=true;await evalPage('pollLaunch()');unreachable=false;
    assert.match(get('home-workflow-status').textContent,/unavailable.*Retrying/);
    externalLaunch={...externalLaunch,outcome:'Started'};await evalPage('pollLaunch()');
    assert.match(get('home-workflow-status').textContent,/Start observed/);
    externalLaunch={...externalLaunch,outcome:'Finished'};await evalPage('pollLaunch()');
    assert.match(get('home-workflow-status').textContent,/Application exited/);
    assert.equal(launchAttempts,beforeLaunch);
    followUp=null;installation=null;externalLaunch=null;await evalPage('refreshEngine()');
    const pkg={format:'Package',path:'Packages/Demo.FPKG',name:'Demo.FPKG',bytes:100,header:'CNT',header_readable:true,title_id:'PPSA12345'};
    ctx.remotePackage=pkg;cat={...cat,games:[pkg],generation:50};
    evalPage("acceptCatalogue({games:[remotePackage],package_catalogue:'available',server_version:'5.0.0-dev',generation:50});selectSource({...remotePackage,source:'network'})");
    await findButton(details,'Check package metadata').onclick();
    assert.match(get('bn-operation-feedback').textContent,/Server metadata matched/);
    assert.match(details.textContent,/FPKG · CNT · 100 bytes · Metadata only/);
    assert(!findButton(details,'Install local package'));
    assert(!findButton(details,'Verify read map'));
    assert(!findButton(details,'Open title reader'));
    assert(!findButton(details,'Prepare title'));
    assert(evalPage("matchesSource(selection().entry,'network-packages')"));
    assert(!evalPage("matchesSource(selection().entry,'local-packages')"));
    assert(get('bn-verify-list').disabled);
    assert(findButton(details,'Launch installed title'));
    assert.equal(evalPage("networkState.includes('5.0.0-dev')"),true);
    const beforePick=installAttempts;
    local={available:true,generation:4,items:[
        {...pkg,source:'local',source_key:'/mnt/usb0/test.FPKG'},
        {...pkg,source:'local',source_key:'/data/other.FPKG',bytes:101},
        {...pkg,source:'local',source_key:'/data/bad.FPKG',header:'FIH'}]};
    await evalPage('refreshLibrary()');
    assert(!findButton(details,'Check and select Internal SSD · /data/other.FPKG'));
    assert(!findButton(details,'Check and select Internal SSD · /data/bad.FPKG'));
    await findButton(details,'Check and select USB · /mnt/usb0/test.FPKG').onclick();
    assert.equal(evalPage('selection().entry.source'),'local');
    assert(findButton(details,'Install local package'));assert.equal(installAttempts,beforePick);
    assert.equal(get('format-filter').value,'local-packages');
    get('format-filter').value='all';
    pkg.transfer='a'.repeat(64);
    evalPage("caps.package_copy=true;selectSource({...remotePackage,source:'network'});showDetails(selection())");
    await findButton(details,'Copy package to SSD').onclick();
    assert.equal(evalPage('selection().entry.source'),'local');
    assert.equal(installAttempts,beforePick);
    assert.match(get('bn-operation-feedback').textContent,/SSD copy complete/);
    get('format-filter').value='all';
    evalPage("acceptCatalogue({games:[],generation:51,package_catalogue:'unsupported'})");
    assert.match(evalPage('networkState'),/Archive browsing only/);
    // No implicit server access when Banana Drive boots with an empty catalogue.
    remoteUnavailable=true;
    const beforeOffline=remoteCalls;
    cat={available:false,games:[],generation:52};
    local={available:true,generation:5,offline_roots:['/mnt/usb1'],items:[
        {source:'local',source_key:'/data/game/ampr_zstd.index',name:'Internal',format:'Zstd',packed_archive:true,title_id:'PPSA12345'},
        {source:'local',source_key:'/mnt/usb0/test.FPKG',name:'External',format:'Package',header_readable:true,title_id:'PPSA54321'}]};
    evalPage("openView('library',false)");
    await evalPage('initialize()');
    assert.equal(remoteCalls,beforeOffline);
    assert.match(get('filter-count').textContent,/usb1/);
    get('format-filter').value='local-packages';await get('rescan').onclick();
    assert.equal(get('game-grid').children.length,1);
    assert.match(get('game-grid').textContent,/USB · FPKG/);
    assert.equal(remoteCalls,beforeOffline);
    get('format-filter').value='usb';await get('rescan').onclick();
    assert.equal(remoteCalls,beforeOffline);
    get('format-filter').value='all';await get('rescan').onclick();
    assert.equal(remoteCalls,beforeOffline+1);
    assert.match(get('bn-operation-feedback').textContent,/Local scan complete/);
    assert.equal(get('game-grid').children.length,2);
    const host=settings.host;
    await get('local-only').onclick();
    assert.equal(settings.enabled,false);assert.equal(settings.host,host);
    await evalPage('initialize()');await get('rescan').onclick();
    assert.equal(remoteCalls,beforeOffline+1);
    evalPage("selectSource(localItems[0])");
    assert.match(details.textContent,/SSD Direct/);
    await findButton(details,'Open title reader').onclick();
    assert.equal(reader.source,'local');
    assert(findButton(details,'Launch installed title').disabled);
    evalPage("updateMounted({...mountedTitle,direct_reader:true,source_key:'/mnt/usb0/test',learning_owner:'local',ssd_learning:false})");
    assert.match(get('active-reader-status').textContent,/Direct read · Learning on/);
    await evalPage('refreshEngine()');
    const listing=get('reader-directory');
    await get('reader-files').onclick();
    const folder=findButton(listing,'data/');
    await folder.onclick();
    assert.match(listing.textContent,/9007199254740993 bytes/);
    await findButton(listing,'Sample a').onclick();
    assert.match(listing.textContent,/196608 bytes read in 3 ranges.*Local reads 2.*LAN reads 1.*SSD cache hits 3.*Decoded RAM hits 1/);
    await findButton(listing,'Check VFS · a').onclick();
    assert.match(listing.textContent,/VFS socket verified · 196608 bytes/);
    await findButton(listing,'Next page').onclick();
    assert.match(listing.textContent,/b · 17 bytes/);
    await findButton(listing,'First page').onclick();
    await findButton(listing,'Up one folder').onclick();
    assert(findButton(listing,'data/'));
    assert(get('detach-title-home').hidden);
    reader.home_preview={name:'Sample',title_id:reader.title_id,sequence:42,icon:'available',metadata_checked:true,boot_bytes:'109'};
    Object.assign(reader,{native_provider_available:true,attachment_state:'Confirmed',native_mount:true,home_state:'Active'});
    evalPage('caps.native_mount=true');await evalPage('refreshEngine()');
    assert.equal(get('home-preview-icon').src,'/api/banana-network/title-icon/42');
    assert(get('detach-title-home').disabled&&get('close-title-reader').disabled);
    reader.home_state='Registered';await evalPage('refreshEngine()');
    assert(!get('detach-title-home').disabled);
    evalPage("updateMounted({...mountedTitle,home_ready:true,mounted_run:{release:'RetryRequired'}})");
    assert.match(get('active-reader-status').textContent,/retry unmount/);
    assert(get('launch-mounted-title').disabled&&get('mount-title-home').disabled);
    assert(!get('close-title-reader').disabled);
    await evalPage('refreshEngine()');
    const countBeforeDetach=closeCalls;
    await get('detach-title-home').onclick();
    assert.equal(closeCalls,countBeforeDetach);assert(reader.reader_open);
    assert(get('detach-title-home').hidden);assert.match(get('bn-result').textContent,/Unmount confirmed/);
    evalPage('caps.mounted_workflow=true;updateMounted(mountedTitle)');
    assert(!get('mount-launch').hidden);
    await get('mount-launch').onclick();
    assert.equal(mountedRequests,1);
    assert.match(get('bn-operation-feedback').textContent,/Tracking mounted session/);
    assert(get('close-title-reader').disabled);
    Object.assign(reader,{mounted_run:null,attachment_state:null,native_mount:false,home_state:'Unregistered'});
    evalPage('caps.native_mount=false');await evalPage('refreshEngine()');
    assert(get('mount-launch').hidden);
    const beforeClose=closeCalls;loseCloseReply=true;
    await get('close-title-reader').onclick();
    assert.equal(closeCalls,beforeClose+1);assert.equal(listing.hidden,true);assert(get('home-preview').hidden);
    assert.match(get('bn-result').textContent,/Confirmed by application status/);
    await folder.onclick();assert.match(get('bn-operation-feedback').textContent,/Reader changed/);
    evalPage("selectSource(localItems[1])");
    await findButton(details,'Check package metadata').onclick();
    assert.match(get('bn-operation-feedback').textContent,/Local header matched/);
    assert(findButton(details,'Install local package'));
    assert(!findButton(details,'Prepare title'));
    assert(!findButton(details,'Open title reader'));
    assert(!findButton(details,'Verify read map'));
    assert.equal(remoteCalls,beforeOffline+1);
    evalPage('selectSource(localItems[0])');
    await findButton(details,'Open and check Home files').onclick();
    assert.match(get('home-file-report').textContent,/Title ID matched.*sample readable/);
    assert.equal(get('launch-installed-copy').hidden,false);
    await get('check-home-reader').onclick();
    assert.match(get('home-file-report').textContent,/Title ID matched.*sample readable.*attachment unavailable/);
    assert.match(get('home-file-report').textContent,/FUSE unknown.*dev.fuse no.*unionfs yes/);
    assert(reader);
    assert.match(get('reader-delivery').textContent,/Waiting for VFS client/);
    evalPage("showReaderDelivery({...mountedTitle,reader_delivery:{connected:true,reads:2,bytes:'9007199254740993'}})");
    assert.match(get('reader-delivery').textContent,/connected · 2 data reads · 9007199254740993 bytes sent/);
    assert(get('export-title').hidden);
    evalPage('caps.title_export=true;updateMounted(mountedTitle)');
    assert(!get('export-title').hidden);
    await get('export-title').onclick();
    assert.equal(reader,null);
    assert.match(get('bn-result').textContent,/Local folder ready/);
    assert.equal(evalPage('selection().entry.source_key'),local.items.at(-1).source_key);
    evalPage('selectSource(localItems[0])');
    await findButton(details,'Open and check Home files').onclick();
    evalPage('caps.folder_mount=true;caps.title_export=true;updateMounted(mountedTitle)');
    assert(!get('export-mount').hidden);
    await get('export-mount').onclick();
    assert.equal(reader,null,get('bn-operation-feedback').textContent);
    assert.equal(exportRegistrations,0);
    assert.match(get('bn-operation-feedback').textContent,/Local copy mounted read-only/);
    await findButton(details,'Unmount folder').onclick();
    evalPage('selectSource(localItems[0])');
    await findButton(details,'Open and check Home files').onclick();
    exportFollow=true;
    evalPage('caps.title_export=true;caps.export_workflow=true;updateMounted(mountedTitle)');
    await get('export-launch').onclick();
    assert.equal(exportRegistrations,1,get('bn-operation-feedback').textContent);
    assert.equal(evalPage('followUp.installation_generation'),34);
    exportFollow=false;
    await evalPage('refreshEngine()');
    evalPage('selectSource(localItems[0])');
    await findButton(details,'Open and check Home files').onclick();
    await get('launch-installed-copy').onclick();
    assert.equal(reader,null);
    assert.equal(evalPage('launchJob.generation'),22);
    evalPage('paintSelectedHome()');
    assert.equal(get('home-workflow').hidden,false);
    assert.match(get('home-workflow-status').textContent,/waiting for start/);
    externalLaunch={...externalLaunch,generation:23,outcome:'Started'};
    await evalPage('pollLaunch()');
    assert.match(get('home-workflow-status').textContent,/tracking changed/);
    assert.equal(evalPage('launchJob.generation'),22);
    assert.match(get('bn-operation-feedback').textContent,/Tracking the installed copy/);
    externalLaunch=null;
    // Stop remains disabled for an active owned operation and follows API acceptance.
    stopAvailable=false;await evalPage('refreshEngine()');
    assert.equal(findButton(sys,'Stop Monkey Mount').disabled,true);
    stopAvailable=true;await evalPage('refreshEngine()');
    const stop=findButton(sys,'Stop Monkey Mount');
    assert.equal(stop.disabled,false);
    await stop.onclick();
    assert.equal(stopRequests,1);
    assert.equal(evalPage('ready'),false);
    assert.equal(get('engine-state').textContent,'Stopping');
    assert.match(sys.textContent,/Management stop accepted/);
    console.log('PS5 web refresh regression: PASS (six views, generated DOM/API fixtures)');
}
test().catch(error=>{console.error(error);process.exitCode=1;});
