// SPDX-License-Identifier: GPL-3.0-or-later
// Independent RC8 Network Settings page; no legacy engine globals.
'use strict';
const $=id=>document.getElementById(id);
const keys=['enabled','host','port','root','scan_depth','timeout_sec','cache_limit_mib','debug','logging','notifications','playgo','workers','ram_mib','prefetch','reconnect'];
let busy=false,ready=false,games=[],caps={},savedConfig=null,catalogueGeneration=null,installedRows=[],networkState='Network not checked.',networkError=false;
let mountedTitle=null;
const message=s=>{$('bn-operation-feedback').textContent=s;$('latest-operation').textContent=s;};
const result=v=>{$('bn-result').textContent=typeof v==='string'?v:JSON.stringify(v,null,2);};
function node(tag,text){const e=document.createElement(tag);e.textContent=text;return e;}
function button(text,fn){const b=node('button',text);b.type='button';b.className='btn secondary';b.onclick=fn;return b;}
function apply(v){savedConfig={...v};localModeControls();for(const k of keys){const e=$('bn-'+k);if(e.type==='checkbox')e.checked=v[k]===true;else e.value=v[k]??'';}}
function read(){const v={};for(const k of keys){const e=$('bn-'+k);v[k]=e.type==='checkbox'?e.checked:e.type==='number'?Number(e.value):e.value.trim();}return v;}
async function req(op,data){
    const headers={};
    if(data!==undefined)headers['Content-Type']='application/json';
    const r=await fetch('/api/banana-network/'+op,{method:data===undefined?'GET':'POST',headers,
        body:data===undefined?undefined:JSON.stringify(data),cache:'no-store',credentials:'omit'});
    const v=await r.json();if(!r.ok)throw Error(v.error||('HTTP '+r.status));return v;
}
async function run(fn){
    if(busy)return;
    busy=true;message('Operation running…');$('bn-progress-title').textContent='Working';$('bn-progress').removeAttribute('value');
    try{const outcome=await fn();if(outcome===false)return;message('Request completed. See result.');$('bn-progress-title').textContent='Complete';$('bn-progress').value=100;}
    catch(e){message('Request failed: '+e.message);result(e.message);$('bn-progress-title').textContent='Failed';$('bn-progress').value=0;}
    finally{busy=false;}
}
function localModeControls(){
    const b=$('local-only');
    b.disabled=!ready||!!mountedTitle;
    b.textContent=savedConfig?.enabled?'Use local only':'Network settings';
    b.title=mountedTitle?'Close the reader before switching sources':
        savedConfig?.enabled?'Disable Banana Network and keep the saved server settings':'Configure or enable Banana Network';
}
function controls(){
    localModeControls();
    for(const k of keys)$('bn-'+k).disabled=!ready;
    for(const id of ['bn-test','bn-browse','bn-up','bn-search','bn-installed-refresh','bn-preview-cache','bn-clear-old-cache','bn-logs'])$(id).disabled=!ready;
    $('bn-form').querySelector('button[type=submit]').disabled=!ready;
    $('bn-repair').disabled=!ready||!caps.reader_recovery||mountedTitle?.source!=='network';
    $('bn-reader-status').disabled=$('bn-runtime-log').disabled=!ready||!caps.runtime_log;
    $('bn-clear-old-cache').disabled=!ready||!!mountedTitle;
    $('bn-pause-recovery').disabled=$('bn-repair').disabled;
    $('bn-repair').title='Recover an existing verified network reader; does not repair native mounts.';
    $('bn-home-title').disabled=!ready||!caps.home_diagnostics||![...games,...localItems].some(g=>validTitle(g.title_id));
    $('bn-home-sourceguard').textContent='Selected-title native observation only; network Home ownership is not verified.';
    // These are saved preferences, not evidence of applied native behavior.
    $('bn-playgo').title='Desired preference only';$('bn-notifications').title='Desired preference only';
    for(const id of ['rescan','search','format-filter','check-home-journal'])$(id).disabled=!ready;
    $('engine-state').textContent=ready?'Connected':'Not connected';$('platform-badge').textContent=ready?'Monkey Engine':'Not connected';
}
async function installed(){
    installedRows=[];renderLibrary();
    $('bn-installed-count').textContent='—';
    $('bn-installed').textContent='Installation status not verified.';
    const v=await req('installed');
    $('bn-installed-count').textContent='Unverified';
    const out=$('bn-installed');out.replaceChildren(node('p',v.message));
    installedRows=v.available?(v.games||[]):[];homeChoices();renderLibrary();
    if(!v.available)return;
    $('bn-installed-count').textContent=String(installedRows.filter(g=>g.installation==='present').length);
    out.append(node('p','Checked '+v.checked+' / '+v.total_candidates+' catalogue IDs · Unknown: '+v.unknown+
        ' · Absent: '+v.absent+(v.truncated?' · Query limit reached':'')));
    for(const g of installedRows){
        const row=document.createElement('article');row.className='bn-card';
        row.append(node('h3',g.title_name||g.title_id),
            node('p',g.title_id+' · '+g.installation+' · '+(g.local_candidates||0)+' local · '+g.network_candidates+' network candidate(s)'),
            node('p','Native presence only. Network ownership and Home visibility unverified.'),
            button('Home diagnostics',()=>run(()=>homeStatus(g.title_id))));
        out.append(row);
    }
    if(!installedRows.length)out.append(node('p','No native presence confirmed among checked catalogue IDs.'));
}
function scope(v){return JSON.stringify(keys.map(k=>v?.[k]??null));}
function networkStatus(s,error=false){
    networkState=s;networkError=error;$('bn-connection').textContent=s;
    const e=$('rc3-network-summary');e.textContent=s;e.className='rc3-network-status'+(error?' error':s.startsWith('Network connected')?' connected':'');
}
function invalidateCatalogue(){
    games=[];installedRows=[];catalogueGeneration=null;
    $('bn-folders').replaceChildren();$('bn-count').textContent='—';$('bn-installed-count').textContent='Unverified';
    $('bn-installed').textContent='Refresh the current catalogue first.';
    $('bn-home-sourceguard').textContent='Network ownership not verified.';
    networkStatus('Network catalogue not checked.');render();
}
async function save(){
    const before=scope(savedConfig),v=await req('settings',read());apply(v);
    if(before!==scope(v))invalidateCatalogue();
    return v;
}
async function maintainMap(request,force){
    if(mountedTitle)throw Error('Close the reader before read map maintenance');
    if(force&&!confirm('Repair shared map geometry and clear invalid SSD marks? Only the index and private cache are read.')){
        message('Cancelled');$('bn-progress-title').textContent='Cancelled';return false;
    }
    const v=await req('read-map',{...request,force});
    result(v);
    if(!v.verified_read_map_ready){
        message('Read map '+v.map_before+(v.requires_preparation?'. Full preparation required.':'. Use Rebuild read map.'));
        $('bn-progress-title').textContent='Read map needs attention';return false;
    }
    message((v.rebuilt?'Read map rebuilt':'Read map verified')+' · '+v.volumes+' volumes · '+v.blocks+' blocks'+(v.cache_attached?' · SSD checked '+v.cache_checked+' · cleared '+v.cache_cleared:' · SSD cache not attached'));
    $('bn-progress-title').textContent='Complete';$('bn-progress').value=100;return false;
}
async function stageNetwork(game,force){
    const generation=catalogueGeneration;
    if(generation===null||!games.some(g=>g.ordinal===game.ordinal&&g.path===game.path))throw Error('Refresh network catalogue');
    if(mountedTitle)throw Error('Close the active reader before preparing a cache');
    return maintainMap({source:'network',path:game.path,ordinal:game.ordinal,generation},force);
}
let cancelBatch=false;
function filteredGames(){
    const q=$('bn-search').value.toLowerCase();
    return games.filter(g=>[g.name,g.title_id,g.title_name,g.path].join(' ').toLowerCase().includes(q));
}
async function prepareVisible(force){
    const rows=filteredGames().filter(g=>g.format!=='Package'),generation=catalogueGeneration;
    if(!rows.length||generation===null||mountedTitle)throw Error('Close the reader and refresh the network catalogue first');
    if(!confirm((force?'Rebuild':'Verify')+' shared read maps for '+rows.length+' displayed network entries?'+(force?' Repair geometry and clear invalid SSD marks without reading source volumes.':''))){
        message('Cancelled before preparation');$('bn-progress-title').textContent='Cancelled';return false;
    }
    const stop=$('bn-cancel-batch'),progress=$('bn-progress'),label=$('bn-progress-title');
    cancelBatch=false;stop.hidden=false;stop.disabled=false;
    const summary={total:rows.length,completed:0,failed:[],stopped:false};
    try{
        for(const game of rows){
            if(cancelBatch||generation!==catalogueGeneration){summary.stopped=true;break;}
            label.textContent=(force?'Rebuilding ':'Verifying ')+(summary.completed+1)+' / '+rows.length;
            $('bn-progress-file').textContent=game.title_name||game.path;
            try{
                const v=await req('read-map',{source:'network',generation,path:game.path,ordinal:game.ordinal,force});
                if(!v.verified_read_map_ready)throw Error('Read map '+(v.map_before||'unverified'));
            }catch(e){
                summary.failed.push({path:game.path,error:e.message});
                if(/stale|catalogue|idle|paused|reader|fetch|network error/i.test(e.message))cancelBatch=true;
            }
            summary.completed++;progress.value=100*summary.completed/rows.length;
        }
    }finally{stop.hidden=true;$('bn-progress-file').textContent='';}
    result(summary);
    label.textContent=(summary.stopped?'Stopped':'Finished')+' · '+summary.completed+' / '+rows.length;
    message((summary.completed-summary.failed.length)+' maps ready · '+summary.failed.length+' failed · '+(rows.length-summary.completed)+' skipped');
    return false;
}
$('bn-verify-list').onclick=()=>run(()=>prepareVisible(false));
$('bn-rebuild-list').onclick=()=>run(()=>prepareVisible(true));
$('bn-cancel-batch').onclick=()=>{cancelBatch=true;$('bn-cancel-batch').disabled=true;};
function learningOwner(owner){
    return ({server:'Server',local:'PS5','server-lan-local-usb':'Server (LAN) + PS5 (local)',off:'Off'})[owner]||'Unknown';
}
function blockActivity(b){
    if(!b)return '';
    const counts=[['Local reads',b.local_reads],['LAN reads',b.lan_reads],['SSD cache hits',b.ssd_hits],
        ['Packed RAM hits',b.packed_ram_hits],['Decoded RAM hits',b.decoded_ram_hits]];
    return counts.filter(([,n])=>n>0).map(([label,n])=>label+' '+n).join(' · ')||'No block counters recorded';
}
async function sampleReaderFile(generation,path,report,socket=false){
    if(!mountedTitle||mountedTitle.reader_generation!==generation||mountedTitle.attachment_state||homeInUse(mountedTitle))
        throw Error('Select an idle, unattached reader.');
    report.textContent='Reading sample…';
    try{
        const sample=await req(socket?'socket-sample':'reader-sample',{reader_generation:generation,path});
        if(sample.reader_generation!==generation||mountedTitle?.reader_generation!==generation||sample.path!==path)
            throw Error('Reader changed. Reopen the file list.');
        if(socket&&sample.via_socket!==true)throw Error('Socket path not confirmed.');
        report.textContent=(socket?'VFS socket verified · ':'')+sample.sample_bytes+' bytes read in '+sample.windows+
            (sample.windows===1?' range':' ranges')+' · '+(sample.elapsed_us/1000).toFixed(2)+' ms · '+blockActivity(sample.blocks);
        result(report.textContent);
    }catch(error){report.textContent='Sample failed · '+error.message;throw error;}
}
function clearReaderFiles(){
    const out=$('reader-directory');
    out.hidden=true;out.replaceChildren();
    $('reader-files').textContent='Browse reader files';
}
async function readerFiles(generation,path='',after=null){
    if(!mountedTitle||mountedTitle.reader_generation!==generation)throw Error('Reader changed. Reopen the file list.');
    const page=await req('reader-directory',{reader_generation:generation,path,after});
    if(page.reader_generation!==generation||mountedTitle?.reader_generation!==generation||page.path!==path){
        clearReaderFiles();throw Error('Reader changed. Refresh application status.');
    }
    const out=$('reader-directory');
    const go=(label,folder,cursor=null)=>button(label,()=>run(()=>readerFiles(generation,folder,cursor)));
    out.replaceChildren(node('h3','Reader files · /'+path));
    if(path)out.append(go('Up one folder',path.split('/').slice(0,-1).join('/')));
    if(after)out.append(go('First page',path));
    for(const entry of page.entries){
        const full=path?path+'/'+entry.name:entry.name;
        if(entry.directory){out.append(go(entry.name+'/',full));continue;}
        out.append(node('p',entry.name+' · '+entry.bytes+' bytes'));
        if(caps.reader_sample&&entry.bytes!=='0'&&!mountedTitle.attachment_state&&!homeInUse(mountedTitle)){
            const report=node('p','');
            const check=button('Sample '+entry.name,()=>run(()=>sampleReaderFile(generation,full,report)));
            check.title='Read up to 192 KiB across the file. No contents are sent to the browser.';
            out.append(check);
            if(caps.socket_sample){
                const via=button('Check VFS · '+entry.name,()=>run(()=>sampleReaderFile(generation,full,report,true)));
                via.title='Read through a separate local socket client. No export or launch.';
                out.append(via);
            }
            out.append(report);
        }
    }
    if(!page.entries.length)out.append(node('p','Empty folder'));
    if(page.next)out.append(go('Next page',path,page.next));
    out.hidden=false;$('reader-files').textContent='Hide reader files';
}
$('reader-files').onclick=()=>run(async()=>{
    if(!$('reader-directory').hidden){clearReaderFiles();return;}
    await readerFiles(mountedTitle?.reader_generation);
});
function showHomePreview(card,open){
    const panel=$('home-preview'),icon=$('home-preview-icon');
    if(!card?.metadata_checked||!validTitle(card.title_id)||!Number.isSafeInteger(card.sequence)){
        panel.hidden=true;icon.hidden=true;icon.removeAttribute('src');delete panel.dataset.sequence;return;
    }
    panel.hidden=false;
    $('home-preview-name').textContent=(open?'Reader':'Last prepared')+' · '+card.name+' · '+card.title_id;
    const detail=$('home-preview-summary');
    detail.textContent='Home preview · Boot file readable ('+card.boot_bytes+' bytes) · Title ID checked · Icon '+card.icon;
    if(panel.dataset.sequence===String(card.sequence))return;
    panel.dataset.sequence=String(card.sequence);
    icon.hidden=true;icon.removeAttribute('src');
    if(card.icon==='available'){
        icon.onload=()=>{if(panel.dataset.sequence===String(card.sequence))icon.hidden=false;};
        icon.onerror=()=>{if(panel.dataset.sequence===String(card.sequence))icon.hidden=true;};
        icon.src='/api/banana-network/title-icon/'+card.sequence;
    }
}
function homeInUse(v){
    return ['LaunchRequested','Active','Suspended'].includes(v?.home_state);
}
function showReaderDelivery(v){
    const row=$('reader-delivery'),d=v?.reader_delivery;
    row.hidden=!v?.local_reader_socket;
    row.textContent=row.hidden?'':(d?.connected?'VFS client connected':d?'VFS client disconnected':'Waiting for VFS client')+
        ' · '+(d?.reads??0)+' data reads · '+(d?.bytes??'0')+' bytes sent'+(d?.blocks&&d.reads?' · '+blockActivity(d.blocks):'');
}
function updateMounted(v){
    showReaderDelivery(v);
    if(v?.reader_open||mountedTitle)showHomePreview(v?.home_preview,true);
    if(!v?.reader_open||v.reader_generation!==mountedTitle?.reader_generation)clearReaderFiles();
    $('reader-files').hidden=!v?.reader_open||!caps.reader_directory;
    mountedTitle=v?.reader_open===true?v:null;
    $('active-title-reader').hidden=!mountedTitle;
    if(mountedTitle?.source!=='network')$('bn-source-health').textContent='No network reader open.';
    else if($('bn-source-health').textContent==='No network reader open.')$('bn-source-health').textContent='Reader open · refresh for current volume status.';
    const provider=mountedTitle?.native_provider_available===true&&caps.native_mount===true;
    const attachment=mountedTitle?.attachment_state;
    const state=mountedTitle?.home_state;
    const release=mountedTitle?.mounted_run?.release;
    const nativeText=release==='RetryRequired'?'Release failed · retry unmount when idle':
        release==='WaitingForIdle'?'Exit observed · waiting for idle':
        mountedTitle?.native_mount===true?
        'Native attachment confirmed · Home '+state:
        attachment==='Uncertain'?'Native attachment uncertain; close/reconcile before retry':
        provider?'Native attachment not yet confirmed':'Native archive attachment unavailable';
    $('active-reader-status').textContent=mountedTitle?
        (mountedTitle.title_id+' · '+(mountedTitle.local_replica?'Network + '+mountedTitle.local_replica:mountedTitle.source)+
        (mountedTitle.usb_fill?' · USB → SSD '+mountedTitle.usb_fill.written+' written, '+mountedTitle.usb_fill.pending+' pending'+(mountedTitle.usb_fill.stopped?' · stopped':''):'')+
        ' · '+(mountedTitle.copy_mode||'Mode unknown')+(mountedTitle.direct_reader?(storageClass(mountedTitle)==='ssd'?' · SSD Direct · Learning ':' · Direct read · Learning ')+((storageClass(mountedTitle)==='ssd'?mountedTitle.ssd_learning:mountedTitle.learning_owner==='local')?'on':'off'):'')+
        (!mountedTitle.direct_reader&&mountedTitle.learning_owner?' · Learning '+learningOwner(mountedTitle.learning_owner):'')+
        (mountedTitle.map_reused===true?' · Read map reused':mountedTitle.map_reused===false?' · Read map created':'')+
        ' · '+mountedTitle.files+' files · Reader open · '+
        (mountedTitle.local_reader_socket?'Local reader socket ready · Generation '+mountedTitle.reader_generation+' · ':'')+nativeText):'';
    $('export-title').hidden=!caps.title_export||!mountedTitle||!!attachment;
    $('export-title').disabled=homeInUse(mountedTitle)||!!mountedTitle?.mounted_run;
    $('export-mount').hidden=$('export-title').hidden||!caps.folder_mount||!!caps.folder_view;
    $('export-mount').disabled=$('export-title').disabled;
    $('export-launch').hidden=$('export-title').hidden||!caps.export_workflow;
    $('export-launch').disabled=$('export-title').disabled;
    $('check-home-reader').disabled=!mountedTitle||!!attachment||homeInUse(mountedTitle);
    $('home-file-report').textContent='';
    const copy=$('launch-installed-copy');
    copy.hidden=!mountedTitle||!caps.reader_installed_launch||!!attachment||!validTitle(mountedTitle.title_id);
    copy.disabled=copy.hidden||homeInUse(mountedTitle);
    copy.title='Checks the installed copy before closing this reader. The archive will not be launched.';
    $('mount-title-home').hidden=!provider;
    $('mount-title-home').disabled=!provider||!!mountedTitle?.mounted_run||mountedTitle?.home_ready===true||
        attachment==='Uncertain'||(state!=='Unregistered'&&state!=='Registered');
    $('mount-launch').hidden=!provider||!caps.mounted_workflow||!!attachment;
    $('mount-launch').disabled=$('mount-title-home').disabled;
    $('launch-mounted-title').hidden=!provider;
    $('launch-mounted-title').disabled=!provider||!!mountedTitle?.mounted_run||mountedTitle?.home_ready!==true;
    const detach=$('detach-title-home');
    detach.hidden=!provider||!attachment;
    detach.disabled=detach.hidden||homeInUse(mountedTitle);
    detach.textContent=attachment==='Uncertain'?'Reconcile and unmount':'Unmount and keep reader';
    $('close-title-reader').disabled=!mountedTitle||homeInUse(mountedTitle);
    $('close-title-reader').textContent=attachment?'Unmount and close reader':'Close title reader';
    controls();
}
async function launchInstalledCopy(){
    const active=mountedTitle;
    if(!active||active.attachment_state||homeInUse(active)||!caps.reader_installed_launch)throw Error('Refresh reader status.');
    const id=active.title_id;
    const evidence=await req('home-status',{title_id:id});
    if(evidence.installation!=='NotInstallingPresent')throw Error('No confirmed installed copy of '+id+'. Reader remains open.');
    if(!confirm('Close the reader and launch the PS5-installed copy of '+id+'? This will not launch the archive.')){
        message('Cancelled. Reader remains open.');$('bn-progress-title').textContent='Cancelled';$('bn-progress').value=0;return false;
    }
    try{
        const reply=await req('launch-installed-copy',{reader_generation:active.reader_generation,title_id:id,
            confirm:'close-reader-and-launch-installed-copy'});
        if(!reply.accepted||reply.reader_open!==false||reply.title_id!==id||!Number.isSafeInteger(reply.launch_generation))
            throw Error('Installed launch not confirmed');
        if(!followUp?.pending)followUp=null;
        launchJob={title_id:id,generation:reply.launch_generation,outcome:'Accepted'};
        updateMounted(null);render();paintSelectedHome();result(reply);
        message('Installed copy requested · '+id+' · Waiting for PS5 start confirmation.');
        $('bn-progress-title').textContent='Launch submitted';return false;
    }catch(error){
        // A failed reply can follow a successful close or an accepted launch.
        // Observe once, never resubmit a launch automatically.
        const current=await req('engine-status').catch(()=>null);
        if(!current)throw Error('Reader and launch status unknown. Refresh application status before retrying.');
        launchJob=current.external_launch??null;
        updateMounted(current.mounted_title);render();paintSelectedHome();
        if(activeLaunch(launchJob)&&launchJob.title_id===id){
            message('Tracking the installed copy · '+id+' · '+launchJob.outcome);
            $('bn-progress-title').textContent='Tracking launch';result(launchJob);return false;
        }
        throw Error(error.message+(current.preview_open?'':' Reader closed.'));
    }
}
async function requestMountedHome(launch,combined=false){
    if(!mountedTitle||!caps.native_mount||mountedTitle.native_provider_available!==true)throw Error('Native archive attachment unavailable');
    const generation=mountedTitle.reader_generation,id=mountedTitle.title_id;
    if(combined&&(!caps.mounted_workflow||mountedTitle.attachment_state||!validTitle(id)))throw Error('Select an unattached title.');
    const prompt=combined?'Mount '+id+', register it if needed and request launch after confirmation?':
        launch?'Request launch of this confirmed mounted title?':'Attach this prepared title and request Home registration if needed?';
    if(!confirm(prompt)){message('Cancelled.');$('bn-progress-title').textContent='Cancelled';return false;}
    try{
        const v=combined?await req('mount-and-launch',{reader_generation:generation,title_id:id,confirm:'mount-and-launch-prepared'}):
            await req(launch?'launch-mounted':'mount-home',{reader_generation:generation,
                confirm:launch?'launch-mounted-title':'mount-prepared-title'});
        if(v.mounted_title?.reader_generation!==generation||v.mounted_title.title_id!==id)throw Error('Reader identity changed');
        if(launch&&(!v.accepted||v.title_id!==id||!Number.isSafeInteger(v.launch_generation)||
            v.mounted_title.mounted_run?.launch_generation!==v.launch_generation))throw Error('Check launch status.');
        updateMounted(v.mounted_title);render();result(v);
        if(launch){
            message('Launch submitted · '+id+' · Waiting for foreground confirmation.');
            $('bn-progress-title').textContent='Launch submitted';return false;
        }
    }catch(error){
        // A service error can leave the native attachment uncertain. Fetch
        // actual state before allowing another request, never invent success.
        try{
            const current=await req('engine-status');
            updateMounted(current.mounted_title);render();
            if(launch&&mountedTitle?.reader_generation===generation&&mountedTitle.title_id===id&&mountedTitle.mounted_run){
                message('Tracking mounted session · '+id+' · '+mountedTitle.home_state);
                $('bn-progress-title').textContent='Tracking launch';return false;
            }
        }
        catch{if(mountedTitle){updateMounted({...mountedTitle,attachment_state:'Uncertain',native_mount:false,home_ready:false});render();}}
        throw error;
    }
}
function sameReader(g){
    return mountedTitle&&mountedTitle.source===g.source&&
        (g.source==='local'?mountedTitle.source_key===g.source_key:
            mountedTitle.path===g.path&&mountedTitle.ordinal===g.ordinal);
}
async function detachTitleHome(){
    const active=mountedTitle;
    if(!active?.attachment_state||!caps.native_mount||!active.native_provider_available||homeInUse(active))
        throw Error('Wait for a confirmed inactive attachment.');
    if(!confirm('Unmount '+active.title_id+' and keep its reader open?')){
        message('Unmount cancelled.');$('bn-progress-title').textContent='Cancelled';$('bn-progress').value=0;return false;
    }
    const generation=active.reader_generation;
    let v;
    try{
        const reply=await req('unmount-home',{reader_generation:generation,confirm:'unmount-keep-reader'});
        if(!reply.unmounted)throw Error('Unmount not confirmed');
        v=reply.mounted_title;
    }catch(error){
        const status=await req('engine-status').catch(()=>null);
        if(!status){
            updateMounted({...active,attachment_state:'Uncertain',native_mount:false,home_ready:false});render();
            throw error;
        }
        v=status.mounted_title;
    }
    updateMounted(v);render();
    if(v?.reader_generation!==generation||!v.reader_open||v.attachment_state!==null||v.native_mount!==false)
        throw Error('Unmount not confirmed for this reader. Check application status.');
    result('Unmount confirmed. Reader remains open.');
}
async function closeTitleReader(){
    if(homeInUse(mountedTitle))throw Error('Wait for the title to exit before closing the reader.');
    if(!mountedTitle)throw Error('No title reader open');
    if(mountedTitle.attachment_state&&!confirm('Unmount this title and close its reader? The original files and saves are preserved.')){
        message('Unmount cancelled.');$('bn-progress-title').textContent='Cancelled';$('bn-progress').value=0;return false;
    }
    let v;
    try{v=await req('reader-close',{reader_generation:mountedTitle.reader_generation,confirm:'close-title-reader'});}
    catch(error){
        // A lost response must not trigger a second detach or close a newer reader.
        const current=await req('engine-status').catch(()=>null);
        if(current&&Object.hasOwn(current,'mounted_title')){
            updateMounted(current.mounted_title);render();
            if(current.mounted_title===null&&current.preview_open===false){
                result('Reader closed. Confirmed by application status.');return;
            }
        }
        throw error;
    }
    if(v.closed!==true)throw Error('Reader close not confirmed');
    updateMounted(null);render();result(v);
}
function preparationButton(g,local=null,label='Prepare title'){
    const b=button(label,()=>run(()=>openTitleReader(g,local,false,false,true)));
    b.disabled=!ready||!!mountedTitle;
    b.title='Prepare the shared read map and release the sources. No Home changes.';
    return b;
}
function offerLocalPackages(out,remote,sources){
    if(!caps.title_preparation||!validTitle(remote.title_id)||!remote.header_readable||
        !Number.isSafeInteger(remote.bytes)||remote.bytes<=0)return;
    const matches=sources.filter(s=>s.source==='local'&&s.format==='Package'&&s.header_readable&&
        s.title_id===remote.title_id&&s.bytes===remote.bytes&&s.header===remote.header&&packageLabel(s)===packageLabel(remote));
    if(!matches.length)return;
    out.append(node('p','Local candidates share the title ID, size, extension and header type. Contents may differ.'));
    for(const local of matches){
        const generation=localGeneration;
        const pick=button('Check and select '+sourceLabel(local)+' · '+local.source_key,()=>run(async()=>{
            if(mountedTitle||selection()?.entry?.key!==remote.key||generation!==localGeneration)throw Error('Refresh the selection first.');
            const v=await req('check-package',{source:'local',source_key:local.source_key,generation,title_id:local.title_id});
            if(!v.metadata_checked||v.source!=='local'||v.title_id!==local.title_id||v.header!==remote.header||
               v.bytes!==String(remote.bytes)||generation!==localGeneration||selection()?.entry?.key!==remote.key)
                throw Error('Package selection changed. Rescan local storage.');
            if(!selectSource(local)){message('Selection unchanged.');return false;}
            $('format-filter').value='local-packages';$('search').value='';renderLibrary();
            result(v);message('Local package selected · '+local.source_key+' · Installation has not been requested.');
            $('bn-progress-title').textContent='Local header checked';$('bn-progress').value=100;
            return false;
        }));
        pick.disabled=!!mountedTitle;
        out.append(pick);
    }
}
function packageCheckButton(g){
    const b=button('Check package metadata',()=>run(async()=>{
        if(selection()?.entry?.key!==g.key||mountedTitle)throw Error('Refresh the selection and close the reader.');
        const network=g.source==='network';
        const v=await req('check-package',{source:g.source,source_key:network?g.path:g.source_key,
            generation:network?catalogueGeneration:localGeneration,title_id:g.title_id});
        if(!v.metadata_checked||v.title_id!==g.title_id||v.source!==g.source)throw Error('Package check not confirmed');
        result(v);
        message(v.title_id+' · '+v.header+' · '+v.bytes+' bytes · '+(network?'Server metadata matched':'Local header matched')+'. Payload not verified.');
        $('bn-progress-title').textContent='Metadata checked';$('bn-progress').value=100;
        return false;
    }));
    b.disabled=!!mountedTitle||!g.header_readable||!validTitle(g.title_id);
    return b;
}
async function openTitleReader(g,local=null,direct=false,adaptive=false,prepare=false){
    if(mountedTitle)throw Error('Close the current reader first');
    const request=g.source==='local'?{source:'local',generation:localGeneration,source_key:g.source_key}:
        {source:'network',generation:catalogueGeneration,path:g.path,ordinal:g.ordinal};
    if(request.generation===null||(g.source==='local'?!localItems.some(x=>x.source_key===g.source_key&&x.packed_archive):
        !games.some(x=>x.path===g.path&&x.ordinal===g.ordinal)))throw Error('Refresh source catalogue');
    if(direct){
        if(local||g.source!=='local'||!caps.direct_reader)throw Error('Direct reading requires a local archive');
        request.source='local-direct';
    }
    if(local){
        if(!caps.dual_reader||localGeneration===null||!validTitle(g.title_id)||local.title_id!==g.title_id||
            !localItems.some(x=>x.source_key===local.source_key&&x.packed_archive&&x.title_id===g.title_id))
            throw Error('Refresh both source catalogues');
        Object.assign(request,{source:adaptive?'adaptive-network':'dual',source_key:local.source_key,local_generation:localGeneration});
    }
    if(prepare){
        if(!confirm('Prepare '+(local?'both DUAL sources':g.title_id||g.name||g.path)+' and release the reader? First preparation can read all volumes. No installation or Home changes.')){
            message('Preparation cancelled.');$('bn-progress-title').textContent='Cancelled';$('bn-progress').value=0;return false;
        }
        $('bn-progress-title').textContent='Preparing title';
        const v=await req('prepare-title',{...request,confirm:'prepare-title'});
        if(!v.prepared||!v.verified_read_map_ready||v.reader_open!==false||v.dual!==!!local||
            (g.title_id&&v.title_id!==g.title_id))throw Error('Preparation not confirmed. Refresh the catalogue.');
        showHomePreview(v.home_preview,false);
        result(v);
        message(v.title_id+' · '+(v.dual?'DUAL · ':'')+(v.map_reused?'Read map reused':'Read map created')+
            ' · '+v.files+' files · '+v.blocks+' blocks · Reader closed.');
        $('bn-progress-title').textContent='Title prepared';$('bn-progress').value=100;
        return false;
    }
    if(!confirm(adaptive?'Read from network. Use matching USB blocks for idle SSD fill using the active server plan? Enable SSD assistance for this title first.':local?'Verify every local volume against the network read map and open both sources? This reads the full local copy.':'Prepare and open the complete title reader? First preparation reads the packed data; reuse still verifies source identity. This is not a native mount.'))return;
    let v;
    try{v=await req('reader-open',{...request,confirm:'open-title-reader'});}
    catch(error){
        // A dropped reply does not imply the owner failed to open the reader.
        try{const current=await req('engine-status');updateMounted(current.mounted_title);render();}catch{}
        throw error;
    }
    if(v.mounted_title?.reader_open!==true)throw Error('Reader open not confirmed');
    updateMounted(v.mounted_title);render();result(v);
    return v.mounted_title;
}
function checkedReaderButton(g){
    const b=button('Open and check Home files',()=>run(async()=>{
        if(selection()?.entry?.key!==g.key||standardActionHold())throw Error('Refresh the selection and finish the active operation.');
        const opened=await openTitleReader(g);
        if(!opened){message('Reader opening cancelled.');$('bn-progress-title').textContent='Cancelled';return false;}
        if(!sameReader(g)||opened.title_id!==g.title_id||opened.reader_generation!==mountedTitle?.reader_generation)
            throw Error('Reader changed. Check the active title before continuing.');
        return checkCurrentReader();
    }));
    b.disabled=!ready||!caps.title_reader||!!standardActionHold();
    b.className+=' standard-reader-check';
    return b;
}
function readerButton(g){
    const same=sameReader(g),b=button(same?'Close title reader':'Open title reader',()=>run(()=>sameReader(g)?closeTitleReader():openTitleReader(g)));
    b.disabled=!ready||!caps.title_reader||(!same&&!!mountedTitle)||homeInUse(mountedTitle);
    return b;
}
async function profile(game){
    if(!selectSource({...game,source:'network'}))return;
    openView('library',false);
    await sharedProfile(game);
}
function homeChoices(){
    const select=$('bn-home-title'),previous=select.value;
    select.replaceChildren();const blank=node('option','Select a title');blank.value='';select.append(blank);
    const seen=new Set();
    for(const g of [...games,...localItems,...installedRows]){if(!validTitle(g.title_id)||seen.has(g.title_id))continue;seen.add(g.title_id);
        const opt=node('option',g.title_name||g.title_id);opt.value=g.title_id;select.append(opt);}
    select.value=seen.has(selectedGroup)?selectedGroup:seen.has(previous)?previous:'';select.disabled=!ready||!caps.home_diagnostics||!seen.size;
}
async function homeStatus(id){
    if(!id)return;
    $('bn-home-title').value=id;
    const v=await req('home-status',{title_id:id});
    // Per-title observation is advisory; it must not latch a global UI veto.
    homeEvidence.set(id,v);
    if($('bn-home-title').value===id)$('bn-home-sourceguard').textContent=JSON.stringify(v,null,2);
    paintSelectedHome();result(v);
}
function render(){
    const out=$('bn-games');out.replaceChildren();
    const visible=filteredGames(),locked=!ready||!!mountedTitle||!visible.some(g=>g.format!=='Package');
    $('bn-verify-list').disabled=locked||!caps.read_map_maintenance;
    $('bn-rebuild-list').disabled=locked||!caps.read_map_maintenance;
    for(const game of visible){
        const row=document.createElement('article');row.className='bn-card';
        row.append(node('h3',game.title_name||game.name||game.path),node('p',[game.title_id||'Unverified ID',game.version,game.format,game.path].filter(Boolean).join(' · ')),
            node('p',game.ownership?.detail||'Native ownership not verified'));
        row.append(button('Open in Banana Drive',()=>{if(selectSource({...game,source:'network'}))openView('library',false);}));
        if(game.format==='Package'){
            row.append(node('p',networkPackageText(game)));
            out.append(row);continue;
        }
        const settings=button('Game settings',()=>run(()=>profile(game)));settings.disabled=!game.title_id;row.append(settings);
        const verify=button('Verify read map',()=>run(()=>stageNetwork(game,false)));
        verify.disabled=!!mountedTitle||!caps.read_map_maintenance;row.append(verify);
        const rebuild=button('Rebuild read map',()=>run(()=>stageNetwork(game,true)));rebuild.disabled=!!mountedTitle||!caps.read_map_maintenance;row.append(rebuild);
        const home=button('Home diagnostics',()=>run(()=>homeStatus(game.title_id)));home.disabled=!game.title_id||!caps.home_diagnostics;row.append(home);
        // A network catalogue candidate is not an installable local package.
        // Offer the supported installed-title action instead of an inert button.
        const launch=button('Launch installed title',()=>{
            if(!selectSource({...game,source:'network'}))return;
            const selected=selection();
            if(selected?.entry)return launchSelectedTitle(selected.entry,selected.group.title_id);
        });
        launch.disabled=!ready||!!mountedTitle||!caps.standard_launch_request||!validTitle(game.title_id);
        launch.title='Request launch of an OS-installed title; native network mounting is not implied';
        if(caps.title_preparation)row.append(preparationButton({...game,source:'network'}));
        row.append(launch,readerButton({...game,source:'network'}));
        out.append(row);
    }
    if(!out.children.length)out.textContent='No matching network games.';
    homeChoices();renderLibrary();
}
function renderFolders(folders){
    const paths=[...new Set(folders.filter(path=>typeof path==='string'&&path!==''))];
    const folder=(path,label)=>button(label,()=>run(async()=>{$('bn-root').value=path;if(await saveForNetwork())await scan();}));
    $('bn-folders').replaceChildren(folder('','All advertised sources'),...paths.map(path=>folder(path,path)));
    return paths.length;
}
async function scan(){
    if(mountedTitle)throw Error('Close the reader before rescanning');
    networkStatus('Reading server catalogue…');
    try{
        const v=await req('browse',{});const folders=acceptCatalogue(v);
        result({games:games.length,folders,root:v.root});
    }catch(e){invalidateCatalogue();networkStatus('Network unavailable — local sources remain available',true);throw e;}
}
async function connect(){const v=await save();if(!v.enabled){invalidateCatalogue();networkStatus('Network disabled. Local library available.');result('Settings saved.');return;}
    const stats=await req('test',{});networkStatus('Network connected · '+stats.ms+' ms');await scan();result(stats);}
async function attempt(label,fn,errors){try{await fn();}catch(e){errors.push(label+': '+e.message);}}
async function initialize(){
    ready=false;followUp=null;installationJob=null;launchJob=null;mountedTitle=null;standardActionsAvailable=false;installRecoveryReady=false;games=[];installedRows=[];localItems=[];homeEvidence.clear();selectedGroup=null;selectedKey=null;catalogueGeneration=null;controls();render();
    caps=await req('capabilities');apply(await req('settings'));ready=true;controls();
    const errors=[];
    await attempt('Local library',refreshLibrary,errors);
    // The local management endpoint returns only the cached catalogue.
    // Never block startup on a remote scan or a DNS timeout.
    try{await refreshCatalogue();}
    catch{invalidateCatalogue();networkStatus('Network catalogue unavailable. Local library available.',true);}
    await attempt('Installed titles',installed,errors);
    await attempt('Application status',refreshEngine,errors);
    if(currentView!=='advanced'&&currentView!=='system')await attempt('Page',refreshPage,errors);
    if(errors.length)throw Error(errors.join(' · '));
    result('Settings and configured sources loaded.');
}
$('bn-form').onsubmit=e=>{e.preventDefault();if(ready)run(connect);};
async function saveForNetwork(){
    if((await save()).enabled)return true;
    networkStatus('Network disabled. Local library available.');
    result('Enable Banana Network to connect.');
    return false;
}
$('bn-test').onclick=()=>run(async()=>{if(!await saveForNetwork())return;const v=await req('test',{});networkStatus('Network connected · '+v.ms+' ms');result(v);});
$('bn-browse').onclick=()=>run(async()=>{if(await saveForNetwork())await scan();});
$('bn-up').onclick=()=>run(async()=>{$('bn-root').value=$('bn-root').value.split('/').slice(0,-1).join('/');if(await saveForNetwork())await scan();});
$('bn-search').oninput=render;
$('bn-installed-refresh').onclick=()=>run(installed);
$('bn-preview-cache').onclick=()=>run(async()=>result(await req('clear-old-cache',{confirm:'clear-old-cache',preview:true})));
$('bn-clear-old-cache').onclick=()=>run(async()=>{
    const p=await req('clear-old-cache',{confirm:'clear-old-cache',preview:true});
    if(p.preview!==true||!Number.isSafeInteger(p.eligible_bytes)||p.eligible_bytes<0)throw Error('Invalid cleanup preview');
    if(!p.count&&!p.pending&&!p.eligible_bytes){result(p);message('No superseded cache entries.');$('bn-progress-title').textContent='Nothing to clear';return false;}
    if(!confirm('Reclaim '+p.eligible_bytes+' bytes of superseded indexes, preparations and '+(p.retired_maps||0)+' retired private maps? Original files and current preparations remain.'))return;
    result(await req('clear-old-cache',{confirm:'clear-old-cache',preview:false}));
});
$('bn-logs').onclick=()=>run(async()=>result(await req('logs')));
$('detach-title-home').onclick=()=>run(detachTitleHome);
$('export-title').onclick=()=>run(()=>exportTitle(false));
$('export-launch').onclick=()=>run(()=>exportTitle(true));
$('export-mount').onclick=()=>run(()=>exportTitle(false,true));
async function exportTitle(follow,mount=false){
    const active=mountedTitle;
    if(!active||active.attachment_state||homeInUse(active)||!caps.title_export)throw Error('Refresh the reader first.');
    if(follow&&!caps.export_workflow)throw Error('Registration workflow unavailable.');
    if(mount){
        if(follow||!caps.folder_mount||caps.folder_view)throw Error('Refresh the folder mount status first.');
        const check=await req('check-home-reader',{reader_generation:active.reader_generation});
        if(check.reader_generation!==active.reader_generation||check.title_id!==active.title_id||
            !check.metadata_matched||!check.boot_sample_read||mountedTitle?.reader_generation!==active.reader_generation)
            throw Error('Reader changed or incomplete. Export skipped.');
        if(check.mount_environment?.nullfs===false)throw Error('Console reports no nullfs support. Export skipped.');
    }
    const intent=mount?'Then request a private read-only folder mount. Keep this page open. The copy remains after unmount or mount failure. No Home registration or launch.':follow?'Then register the exported folder and launch after PS5 confirmation. Keep this page open until registration is submitted.':
        'Registration and launch are separate actions.';
    if(!confirm('Write a full uncompressed copy of '+active.title_id+' to the private local folder and close the reader on success? '+intent)){
        message('Export cancelled.');$('bn-progress-title').textContent='Cancelled';$('bn-progress').value=0;return false;
    }
    const cancel=$('cancel-title-export');
    let cancelled=false,job;
    cancel.hidden=false;cancel.onclick=()=>{cancelled=true;};
    const token=()=>({ticket:job.ticket,step:job.step});
    try{
        job=await req('title-export',{reader_generation:active.reader_generation,confirm:follow?'export-register-and-launch':'export-full-title'});
        while(!job.complete){
            if(cancelled){
                await req('export-cancel',token());
                message('Export cancelled. Reader remains open.');$('bn-progress-title').textContent='Cancelled';$('bn-progress').value=0;return false;
            }
            $('bn-progress-title').textContent=job.scanning?'Checking title size':'Exporting title';
            if(!job.scanning&&job.size)$('bn-progress').value=Math.floor(100*job.bytes/job.size);
            message(job.scanning?'Checking title size…':job.bytes+' / '+job.size+' bytes written');
            job=await req('export-next',token());
        }
        cancel.hidden=true;
        if((follow||mount)&&(job.title_id!==active.title_id||job.reader_generation!==active.reader_generation||
            typeof job.source_key!=='string'))throw Error('Export identity changed. Follow-up skipped.');
        caps.title_export=false;
        if(mountedTitle?.reader_generation!==active.reader_generation)throw Error('Copy complete. Reader changed. Rescan local sources.');
        try{await closeTitleReader();}catch{throw Error('Copy complete. Check the reader status and rescan local sources.');}
        await refreshLibrary();
        const folder=localItems.find(x=>x.format==='Folder'&&x.source_key===job.source_key&&x.title_id===active.title_id);
        if(!folder||!selectSource(folder))throw Error('Copy complete. Select the exported folder in the local library.');
        $('format-filter').value='all';$('search').value='';renderLibrary();
        if(follow||mount){
            if(!folder.directory_ready||selection()?.entry?.source_key!==job.source_key||!Number.isSafeInteger(localGeneration))
                throw Error('Copy complete. Exported folder could not be verified.');
            if(mount){
                try{
                    await changeFolderView('mount-folder',{generation:localGeneration,source_key:job.source_key,
                        title_id:active.title_id,confirm:'mount-read-only'});
                }catch(e){throw Error('Local copy retained. Check folder mount status before retrying. '+e.message);}
                const view=caps.folder_view;
                if(!view?.confirmed||view.read_only!==true||view.title_id!==active.title_id)
                    throw Error('Local copy retained. Read-only mount unconfirmed.');
                message('Local copy mounted read-only · '+view.target);
                $('bn-progress-title').textContent='Folder mounted';$('bn-progress').value=100;
                return false;
            }
            const reply=await submitStandard('register-folder',{generation:localGeneration,source_key:job.source_key,
                title_id:active.title_id,confirm:'register-folder-and-launch'});
            homeEvidence.delete(active.title_id);result(reply);
            return trackInstallation(active.title_id,reply);
        }
        result('Local folder ready · '+job.bytes+' bytes. Review the folder and choose registration separately.');
    }finally{cancel.hidden=true;cancel.onclick=null;}
}
$('close-title-reader').onclick=()=>run(closeTitleReader);
$('check-home-reader').onclick=()=>run(checkCurrentReader);
async function checkCurrentReader(){
    const active=mountedTitle,report=$('home-file-report');
    if(!active||active.attachment_state||homeInUse(active))throw Error('Select an unattached reader first.');
    const generation=active.reader_generation;
    report.textContent='Checking Home files…';
    try{
        const v=await req('check-home-reader',{reader_generation:generation});
        if(mountedTitle?.reader_generation!==generation||v.reader_generation!==generation||v.title_id!==active.title_id)
            throw Error('Reader changed. Check the current title again.');
        if(!v.metadata_matched||!v.boot_sample_read)throw Error('Home file check incomplete.');
        report.textContent=v.title_id+' · Title ID matched · eboot.bin sample readable · '+
            (v.native_provider_available?'Native provider available. No mount requested.':'Native archive attachment unavailable.');
        if(v.mount_environment){
            const seen=k=>v.mount_environment[k]===true?'yes':v.mount_environment[k]===false?'no':'unknown';
            report.textContent+=' · FUSE '+seen('fuse')+' · /dev/fuse '+seen('fuse_device')+
                ' · NFS '+seen('nfs')+' · nullfs '+seen('nullfs')+' · unionfs '+seen('unionfs');
        }
        result(v);message(report.textContent);
        $('bn-progress-title').textContent='Home files checked';$('bn-progress').value=100;
        return false;
    }catch(error){
        if(mountedTitle?.reader_generation===generation)report.textContent=error.message;
        throw error;
    }
}
$('mount-launch').onclick=()=>run(()=>requestMountedHome(true,true));
$('mount-title-home').onclick=()=>run(()=>requestMountedHome(false));
$('launch-installed-copy').onclick=()=>run(launchInstalledCopy);
$('launch-mounted-title').onclick=()=>run(()=>requestMountedHome(true));
// Refresh only while the network panel is visible. Never queue requests
// behind a long-running preparation or replace a user's operation result.
if(typeof setTimeout==='function'){
    const refreshHealth=async()=>{
        if(!document.hidden&&ready&&!busy&&currentView==='drive'&&caps.runtime_log&&mountedTitle?.source==='network'){
            const generation=mountedTitle.reader_generation;
            try{await readerHealth(false,generation);}
            catch{if(!busy&&mountedTitle?.reader_generation===generation)$('bn-source-health').textContent='Status unavailable · retrying';}
        }
        try{
            if(followUp?.pending)await pollWorkflow();
            else{await pollInstallation();await pollLaunch();}
            if(!document.hidden&&ready&&!busy&&(mountedTitle?.attachment_state||mountedTitle?.local_reader_socket)){
                const current=mountedTitle;
                const state=await req('engine-status').catch(()=>null);
                if(state&&!busy&&mountedTitle===current&&Object.hasOwn(state,'mounted_title')){
                    const next=state.mounted_title;
                    if(next?.reader_generation===current.reader_generation&&!current.attachment_state&&!next.attachment_state){
                        current.reader_delivery=next.reader_delivery;
                        showReaderDelivery(next);
                    }else{updateMounted(next);render();}
                    if(current.mounted_run&&state.mounted_title===null)$('bn-result').textContent='Title reader closed.';
                }
            }
        }
        finally{setTimeout(refreshHealth,followUp?.pending?1000:2500);}
    };
    setTimeout(refreshHealth,2500);
}
async function readerHealth(showLog=false,backgroundGeneration=null){
    const v=await req('runtime-log'),health=$('bn-source-health'),r=v.recovery||{},s=v.sources;
    if(backgroundGeneration!==null&&(busy||mountedTitle?.reader_generation!==backgroundGeneration||currentView!=='drive'))return;
    if(v.mounted_title!==undefined&&(backgroundGeneration===null||JSON.stringify(mountedTitle)!==JSON.stringify(v.mounted_title))){
        updateMounted(v.mounted_title);render();
    }
    const status={paused:'Paused · Recover reader sources to resume',idle:'Idle',healthy:'All known copies available',queued:'Recovery queued',
        checking:'Verifying a volume','copy-restored':'Verified copy restored','waiting-for-idle':'Waiting for idle',
        'retry-wait':'Source offline · retry pending','verification-rejected':'Verification rejected · check the source and retry',
        'recovery-error':'Recovery stopped · check the source and retry'};
    health.textContent=s?s.available+' / '+s.volumes+' volumes available · '+s.missing_copies+' missing copies · '+
        (status[r.state]||'Status unknown')+(r.total?' · '+Math.floor(100*r.bytes/r.total)+'% of current volume':'')+
        ' · Auto reconnect '+(v.automatic?'on':'off'):'No network reader open.';
    if(showLog)result(v);
    $('bn-pause-recovery').disabled=!s||v.paused===true;
    $('bn-repair').textContent=v.paused?'Resume reader recovery':'Recover reader sources';
}
$('bn-reader-status').onclick=()=>run(()=>readerHealth());
$('bn-runtime-log').onclick=()=>run(()=>readerHealth(true));
$('bn-pause-recovery').onclick=()=>run(async()=>{
    if(mountedTitle?.source!=='network')throw Error('Open a network reader first');
    result(await req('recover-reader',{reader_generation:mountedTitle.reader_generation,pause:true}));
    await readerHealth();
});
$('bn-repair').onclick=()=>run(async()=>{
    if(mountedTitle?.source!=='network')throw Error('Open a network reader first');
    const v=await req('recover-reader',{reader_generation:mountedTitle.reader_generation});
    result(v);await readerHealth();
    $('bn-progress-title').textContent=v.queued?'Recovery queued':'No missing copies';
    message(v.queued?'Recovery continues during idle time.':'No known missing copies to recover.');
    return false;
});
$('bn-home-title').onchange=()=>run(async()=>{const id=$('bn-home-title').value;if(id){chooseGroup(id);await homeStatus(id);}});
let localScanNote='';
let currentView='library',localItems=[],selectedGroup=null,selectedKey=null,profileDirty=false,localGeneration=null;
const homeEvidence=new Map();
let installationJob=null,launchJob=null,followUp=null;
function paintWorkflow(){
    const job=followUp,box=$('home-workflow'),cancel=$('cancel-follow-up');
    const linked=job?.launch_generation!=null&&job.launch_generation===launchJob?.generation&&job.title_id===launchJob?.title_id;
    const text={Installing:'Waiting for confirmed installation',Countdown:'Launch in '+job?.seconds+' s',
        Cancelled:'Launch cancelled. Installation was not cancelled.',Expired:'Launch expired. Check installation status.',
        Blocked:'Launch skipped. Check system status before launching manually.',
        Absent:'Installation ended without the title. Launch skipped.',
        Submitted:'Launch submitted. Check system status.',Unconfirmed:'Launch unconfirmed. No automatic retry.'};
    const direct=launchJob&&!linked&&!job?.pending&&(!job||
        (Number.isSafeInteger(job.launch_generation)&&launchJob.generation>job.launch_generation));
    const launchStatus=launchJob?.disconnected?'Launch status unavailable. Retrying.':
        launchLabels[launchJob?.outcome]||'Launch status unknown';
    box.hidden=!job&&!direct;
    cancel.hidden=!job?.pending;
    cancel.disabled=!job?.pending;
    $('home-workflow-status').textContent=direct?launchJob.title_id+' · '+launchStatus:job?job.title_id+' · '+(job.disconnected?'Connection lost. Launch may still proceed.':
        linked?launchStatus:(text[job.phase]||'Check system status')):'';
}
async function pollWorkflow(){
    const job=followUp;
    if(!job?.pending||busy||!ready||document.hidden)return;
    const state=await req('engine-status').catch(()=>null);
    if(busy||job!==followUp)return;
    if(!state){followUp={...job,disconnected:true};paintWorkflow();return;}
    followUp=state.follow_up??null;
    installationJob=state.installation??null;
    launchJob=state.external_launch??null;
    standardActionsAvailable=state.standard_actions_available===true;
    paintSelectedHome();
    if(!followUp?.pending&&!profileDirty)await installed().catch(()=>{});
}
$('cancel-follow-up').onclick=()=>run(async()=>{
    const job=followUp;
    if(!job?.pending)return false;
    try{
        const reply=await req('cancel-follow-up',{title_id:job.title_id,installation_generation:job.installation_generation,
            confirm:'cancel-launch-only'});
        followUp=reply.follow_up;
        message('Launch cancelled. Installation continues independently.');
    }catch(error){
        const state=await req('engine-status').catch(()=>null);
        if(state){followUp=state.follow_up??null;launchJob=state.external_launch??null;}
        else followUp={...job,disconnected:true};
        throw error;
    }finally{paintSelectedHome();}
    return false;
});
function addWorkflow(out,g,id,folder){
    if(!caps.follow_installation||!caps.standard_launch_request||(!folder&&!caps.standard_install_request))return;
    const action=button(folder?'Register and launch':'Install and launch',()=>run(async()=>{
        const generation=localGeneration;
        if(action.disabled||selection()?.entry?.key!==g.key||selection()?.group.title_id!==id)throw Error('Source changed');
        if(!confirm((folder?'Register ':'Install ')+id+' from '+g.source_key+' and launch the installed title after PS5 confirmation? Keep the source connected. Launch continues if you close this page.'))return false;
        const reply=await submitStandard(folder?'register-folder':'install',{generation,source_key:g.source_key,title_id:id,
            confirm:folder?'register-folder-and-launch':'install-package-and-launch'});
        homeEvidence.delete(id);result(reply);
        return trackInstallation(id,reply);
    }));
    action.className+=' standard-workflow';out.append(action);
}
const launchLabels={Accepted:'Launch accepted, waiting for start',Uncertain:'Launch outcome unknown',
        Started:'Start observed',Finished:'Application exited',Rejected:'Launch rejected',
        Lost:'Launch tracking changed. Check system status before retrying.'};
function activeLaunch(job){
    return job&&['Accepted','Started','Uncertain'].includes(job.outcome);
}
async function pollLaunch(){
    const job=launchJob;
    if(!activeLaunch(job)||!ready||busy||document.hidden)return;
    let state;
    try{state=await req('engine-status');}
    catch{
        if(!busy&&launchJob===job){launchJob={...job,disconnected:true};paintSelectedHome();}
        return;
    }
    if(busy||launchJob!==job)return;
    const next=state.external_launch;
    if(next?.title_id!==job.title_id||!Number.isSafeInteger(next.generation)||
        (job.generation!==undefined&&next.generation!==job.generation)){
        launchJob={title_id:job.title_id,generation:job.generation,outcome:'Lost'};
    }else launchJob=next;
    standardActionsAvailable=state.standard_actions_available===true;
    paintSelectedHome();
}
function addPackageCopy(out,g){
    if(!g.transfer)return;
    if(!caps.package_copy){
        out.append(node('p','Package transfer available. Enable and select the private package inbox to copy locally.'));
        return;
    }
    const progress=node('p','');
    const cancel=button('Cancel copy',()=>{cancelled=true;cancel.disabled=true;});
    let cancelled=false;
    cancel.hidden=true;
    const start=button('Copy package to SSD',()=>run(async()=>{
        if(standardActionHold()||selection()?.entry?.key!==g.key)throw Error('Close the reader and select the package again.');
        if(!confirm('Copy '+g.path+' ('+g.bytes+' bytes) to the private SSD inbox? Installation is a separate action.')){
            message('Copy cancelled.');$('bn-progress-title').textContent='Cancelled';return false;
        }
        let job;
        cancelled=false;cancel.disabled=false;cancel.hidden=false;start.disabled=true;
        const request=()=>({ticket:job.ticket,offset:job.offset});
        try{
            job=await req('package-copy',{path:g.path,generation:catalogueGeneration,confirm:'copy-local-package'});
            while(!job.complete){
                if(cancelled){
                    await req('package-cancel',request());job=null;
                    progress.textContent='Copy cancelled.';message(progress.textContent);
                    $('bn-progress-title').textContent='Cancelled';$('bn-progress').value=0;return false;
                }
                const pct=Math.floor(100*job.offset/job.size);
                progress.textContent='Copying to SSD · '+pct+'% · '+job.offset+' / '+job.size+' bytes';
                message(progress.textContent);$('bn-progress-title').textContent='Copying package';$('bn-progress').value=pct;
                job=await req('package-next',request());
            }
            result(job);
            await refreshLibrary();
            const file=localItems.find(x=>x.source_key===job.source_key&&x.title_id===g.title_id&&x.format==='Package');
            if(!file)throw Error('Copy complete. Rescan the package inbox to select the file.');
            if(selection()?.entry?.key===g.key&&selectSource(file)){
                $('format-filter').value='local-packages';$('search').value='';renderLibrary();
            }
            message('SSD copy complete. Header checked. No installation requested.');
            $('bn-progress-title').textContent='Package copied';$('bn-progress').value=100;
            return false;
        }catch(error){
            if(job?.ticket&&!job.complete)await req('package-cancel',request()).catch(()=>{});
            progress.textContent=error.message;throw error;
        }finally{cancel.hidden=true;start.disabled=false;}
    }));
    start.disabled=!!mountedTitle;
    out.append(start,cancel,progress);
}
function networkPackageText(g){
    const status=!g.header_readable?'Unreadable header':!g.title_id?'Title ID unavailable':g.header;
    return packageLabel(g)+' · '+status+' · '+g.bytes+' bytes · '+(g.transfer?'Copy to SSD before installation.':'Metadata only. Select a local package to request installation.');
}
function packageLabel(g){
    if(g.format!=='Package')return g.format;
    return /[.]fpkg$/i.test(g.source_key||g.path||g.name)?'FPKG':'PKG';
}
function installationText(job){
    if(job.lost)return 'Installation tracking changed. Refresh system status before retrying.';
    if(job.disconnected)return 'Installation status unavailable. Retrying without resubmitting.';
    if(job.settled){
        if(job.evidence==='NotInstallingPresent')return 'PS5 confirms installed presence. Check the Home screen.';
        if(job.evidence==='NotInstallingAbsent')return 'Installation ended. The title is absent.';
        return 'Installation ended without confirmed presence.';
    }
    if(/^Installing(?: |$)/.test(job.evidence||''))return 'Installing on PS5. Keep the source connected.';
    if(job.evidence==='NotInstallingPresent')return 'Title present. Completion of this request is still unconfirmed.';
    return job.request_accepted?'Request accepted. Waiting for PS5 installation evidence.':
        'Request outcome unknown. Checking installation status.';
}
function showInstallation(job){
    installationJob=job;
    paintSelectedHome();
}
function trackInstallation(id,reply){
    followUp=reply.follow_up??null;
    if(!Number.isSafeInteger(reply.installation_generation))return;
    showInstallation({title_id:id,generation:reply.installation_generation,request_accepted:reply.accepted,
        settled:reply.presence_confirmed===true,evidence:reply.presence_confirmed?'NotInstallingPresent':'Unknown'});
    const text=installationText(installationJob);
    message(text);$('bn-progress-title').textContent=text;
    if(installationJob.settled)$('bn-progress').value=100;
    else $('bn-progress').removeAttribute('value');
    return false;
}
async function pollInstallation(){
    const job=installationJob;
    if(!job||job.settled||job.lost||busy||!ready||document.hidden)return;
    let state;
    try{state=await req('engine-status');}
    catch{
        if(!busy&&installationJob===job)showInstallation({...job,disconnected:true});
        return;
    }
    if(busy||installationJob!==job)return;
    const next=state.installation;
    if(!next||next.title_id!==job.title_id||next.generation!==job.generation){
        showInstallation({...job,lost:true});
        return;
    }
    standardActionsAvailable=state.standard_actions_available===true;
    installRecoveryReady=state.install_recovery_ready===true;
    homeEvidence.delete(job.title_id);
    showInstallation(next);
    if(!next.settled)return;
    const finish=()=>{
        message(job.title_id+' · '+installationText(next));
        $('bn-progress-title').textContent=installationText(next);
        $('bn-progress').value=next.evidence==='NotInstallingPresent'?100:0;
        return false;
    };
    if(profileDirty){finish();return;}
    await run(async()=>{await installed();return finish();});
}
let standardActionsAvailable=false,installRecoveryReady=false;
const views=['library','drive','advanced','modules','system','about'];
const viewNames=['BANANA DRIVE','NETWORK SETTINGS','ADVANCED SETTINGS','RUNTIME MODULES','SYSTEM & DIAGNOSTICS','ABOUT & CREDITS'];
function openView(name,refresh=true){
    if(!views.includes(name))return;
    currentView=name;
    for(const v of views)$('view-'+v).classList.toggle('active',v===name);
    document.querySelectorAll('.nav [data-view]').forEach(e=>{if(e.dataset.view===name)e.setAttribute('aria-current','page');else e.removeAttribute('aria-current');});
    $('breadcrumb').textContent=viewNames[views.indexOf(name)];
    if(ready&&refresh)run(refreshPage);
}
function validTitle(id){return typeof id==='string'&&/^(PPSA|CUSA)\d{5}$/.test(id);}
function sourceKey(g){
    return g.source==='network'?JSON.stringify(['network',savedConfig?.host,savedConfig?.port,g.path,g.format,g.ordinal]):
        JSON.stringify(['local',g.source_key??g.name,g.format]);
}
function groupedTitles(){
    const all=[...localItems,...games.map(g=>({...g,source:'network'}))],groups=new Map(),seen=new Set();
    for(const g of all){
        const key=sourceKey(g);if(seen.has(key))continue;seen.add(key);
        const id=validTitle(g.title_id)?g.title_id:key;
        if(!groups.has(id))groups.set(id,{key:id,title_id:validTitle(g.title_id)?g.title_id:null,name:g.title_name||g.name||id,sources:[]});
        groups.get(id).sources.push({...g,key});
    }
    return [...groups.values()].sort((a,b)=>a.name.localeCompare(b.name,undefined,{numeric:true}));
}
function selection(groups=groupedTitles()){
    const group=groups.find(g=>g.key===selectedGroup);
    if(!group)return null;
    const entry=group.sources.find(s=>s.key===selectedKey);
    return {group,entry};
}
function allowSelection(){return !profileDirty||confirm('Discard unsaved title profile changes?');}
function chooseGroup(key){
    const group=groupedTitles().find(g=>g.key===key);if(!group)return false;
    if(key===selectedGroup)return true;
    if(!allowSelection())return false;
    profileDirty=false;selectedGroup=key;selectedKey=group.sources[0]?.key??null;
    renderLibrary();homeChoices();return true;
}
function selectSource(g){
    const key=sourceKey(g),group=groupedTitles().find(t=>t.sources.some(s=>s.key===key));
    if(!group||(!allowSelection()&&(selectedKey!==key)))return false;
    profileDirty=false;selectedGroup=group.key;selectedKey=key;renderLibrary();homeChoices();return true;
}
function standardActionHold(){
    if(followUp?.pending)return "Launch queued · "+followUp.title_id;
    if(mountedTitle)return 'Close the active reader before using the PS5 installation or launch service.';
    if(installationJob&&!installationJob.settled&&!installationJob.lost)return 'Installation pending · '+installationJob.title_id;
    if(activeLaunch(launchJob))return 'Launch in progress · '+launchJob.title_id;
    return '';
}
async function submitStandard(op,data){
    const hold=standardActionHold();
    if(hold)throw Error(hold);
    try{return await req(op,data);}
    catch(error){
        // A transport failure can occur after submission. Observe pending
        // work before enabling a retry, but never infer success from title ID.
        const state=await req('engine-status').catch(()=>null);
        if(state){
            if(state.follow_up)followUp=state.follow_up;
            if(state.installation&&!state.installation.settled)installationJob=state.installation;
            if(activeLaunch(state.external_launch))launchJob=state.external_launch;
            paintSelectedHome();
            if(standardActionHold())throw Error('Request unconfirmed. '+standardActionHold());
        }
        throw error;
    }
}
function paintSelectedHome(){
    paintWorkflow();
    const out=$('source-details'),sel=selection(),e=out.querySelector('.selected-home-evidence'),observed=homeEvidence.get(sel?.group.title_id);
    const line=out.querySelector('.installation-state');
    const job=installationJob?.title_id===sel?.group.title_id?installationJob:null;
    const last=launchJob?.title_id===sel?.group.title_id?launchJob:null;
    const launchText=last?.disconnected?'Launch status unavailable. Retrying.':
        last?'Last launch · '+(launchLabels[last.outcome]||'Tracking changed. Check system status.'):'';
    const hold=standardActionHold();
    if(line)line.textContent=[job?installationText(job):'',launchText,mountedTitle||(!job&&!last)?hold:''].filter(Boolean).join(' · ');
    if(e&&sel)e.textContent=JSON.stringify(observed??{network_ownership_verified:false,message:'Check selected title status to confirm installation.'},null,2);
    const install=out.querySelector('.standard-install'),launch=out.querySelector('.standard-launch');
    if(e&&(job||last)&&!observed)e.textContent='';

    const checked=out.querySelector('.standard-reader-check');
    if(checked)checked.disabled=!ready||!caps.title_reader||!!hold;
    const workflow=out.querySelector('.standard-workflow');
    if(workflow){workflow.disabled=!ready||!!hold;workflow.title=hold;}
    const register=out.querySelector('.standard-register');
    if(register){register.disabled=!ready||!!hold;register.title=hold;}
    if(install){
        // Keep support/connection gating, not a cached observation as an
        // authorization decision. The request entry refreshes native state.
        install.disabled=!ready||!caps.standard_install_request||!!hold;
        install.title=hold?hold:install.disabled?'Installation request service unavailable':
            (standardActionsAvailable&&installRecoveryReady?'Request ordinary OS installation of selected package':
             'Request installation; the application checks current system idle and installation recovery');
    }
    if(launch){
        launch.disabled=!ready||!caps.standard_launch_request||!!hold;
        launch.title=hold?hold:launch.disabled?'Installed-title launch service unavailable':
            (standardActionsAvailable&&observed?.standard_launch_available===true?
             'Launch the OS-installed title, not a candidate archive':
             'Request launch; the application checks current installed-title presence and system idle');
    }
}
function launchSelectedTitle(g,id){
    if(!ready||!caps.standard_launch_request||!validTitle(id)||busy)return;
    if(launchJob?.title_id===id&&activeLaunch(launchJob)){message(launchLabels[launchJob.outcome]);return;}
    if(installationJob?.title_id===id&&!installationJob.settled&&!installationJob.lost){message(installationText(installationJob));return;}
    if(!confirm('Request launch of the OS-installed title '+id+'?'))return;
    return run(async()=>{
        if(selection()?.entry?.key!==g.key||selection()?.group.title_id!==id)throw Error('Source changed');
        const generation=g.source==='local'?localGeneration:catalogueGeneration;
        homeEvidence.delete(id);standardActionsAvailable=false;paintSelectedHome();
        const reply=await submitStandard('launch',{title_id:id,source:g.source,generation,confirm:'launch-installed-title'});
        if(reply.accepted!==true)throw Error('Launch acceptance unconfirmed');
        if(!followUp?.pending)followUp=null;
        launchJob={title_id:id,generation:reply.launch_generation,outcome:'Accepted'};
        paintSelectedHome();result(reply);
        message('Launch submitted. Waiting for the PS5 to report a start.');
        $('bn-progress-title').textContent='Launch submitted';
        return false;
    });
}
function storageClass(g){
    if(g.source!=='local')return g.source;
    const path=g.source_key||'';
    if(/^\/mnt\/usb\d+(?:\/|$)/.test(path))return 'usb';
    if(/^\/(?:data|user)(?:\/|$)/.test(path))return 'ssd';
    return 'other';
}
function sourceLabel(g){
    return ({ssd:'Internal SSD',usb:'USB',network:'Network',other:'Local'})[storageClass(g)]||g.source;
}
function matchesSource(s,filter){
    if(filter==='local-packages'||filter==='network-packages'){
        return s.format==='Package'&&s.source===(filter==='local-packages'?'local':'network');
    }
    return filter==='all'||filter==='installed'||s.source===filter||storageClass(s)===filter||
        (filter==='pkg-only'&&packageLabel(s)==='PKG')||(filter==='fpkg-only'&&packageLabel(s)==='FPKG')||
        (filter==='pkg'&&s.format==='Package')||(filter==='folder'&&s.format==='Folder');
}
function renderLibrary(){
    const out=$('game-grid');out.replaceChildren();
    const q=$('search').value.toLowerCase(),filter=$('format-filter').value;
    const all=groupedTitles();
    const present=new Set(installedRows.filter(g=>g.installation==='present').map(g=>g.title_id));
    const match=(g,s)=>matchesSource(s,filter)&&[g.name,g.title_id,s.path,s.source_key,s.name,s.format].join(' ').toLowerCase().includes(q);
    const rows=all.filter(g=>(filter!=='installed'||present.has(g.title_id))&&g.sources.some(s=>match(g,s)));
    $('game-count').textContent=String(all.length);$('filter-count').textContent=rows.length+' displayed · '+all.reduce((n,g)=>n+g.sources.length,0)+' source candidates'+localScanNote;
    for(const g of rows){
        const row=document.createElement('article');row.className='panel';
        const pick=button(g.key===selectedGroup?'Selected':'Details',()=>{return !q&&(filter==='all'||filter==='installed')?chooseGroup(g.key):selectSource(g.sources.find(s=>match(g,s)));});pick.setAttribute('aria-pressed',String(g.key===selectedGroup));
        row.append(node('h3',g.name),node('p',[g.title_id,g.sources.length+' source(s)',...new Set(g.sources.map(s=>sourceLabel(s)+' · '+packageLabel(s)))].filter(Boolean).join(' · ')),pick);out.append(row);
    }
    if(!rows.length)out.append(node('p',filter==='installed'?'No confirmed installed titles among checked candidates. Rescan to refresh.':'No matching candidates. Connect and rescan configured sources.'));
    const s=selection(),detail=$('source-details');
    const signature=JSON.stringify([selectedGroup,selectedKey,s?.group.sources.map(g=>g.key),catalogueGeneration,localGeneration,mountedTitle?.reader_generation,ready,caps.title_reader,caps.folder_mount,caps.folder_view]);
    if(profileDirty&&detail.dataset.signature===signature)return;
    if(detail.dataset.signature!==signature){profileDirty=false;detail.dataset.signature=signature;showDetails(s);}
}
// Browse logical members from the existing checked archive index, without
// a second block table, source extraction or a synthetic native mount.
async function browseArchive(g){
    if(selection()?.entry?.key!==g.key)throw Error('Source changed');
    const request=g.source==='local'?{source:'local',generation:localGeneration,source_key:g.source_key}:
        {source:'network',generation:catalogueGeneration,path:g.path,ordinal:g.ordinal};
    const page=await req('archive-open',request);
    if(selection()?.entry?.key!==g.key){await req('archive-close',{view_id:page.view_id});return;}
    const out=$('source-details');
    out.querySelector('.archive-members')?.remove();
    const panel=document.createElement('section');panel.className='panel archive-members';out.append(panel);
    function show(v){
        panel.replaceChildren(node('h3','Archive files'),
            node('p',v.total===0?'Empty archive':(v.start+1)+'–'+v.end+' / '+v.total),
            node('p','Logical archive contents · metadata only'));
        for(const m of v.members){
            const row=document.createElement('div');row.className='scan-root-line';
            row.append(node('code',m.path),node('span',' · '+m.bytes.toLocaleString()+' B · '+(m.packed?'Packed':'Loose')));
            panel.append(row);
        }
        const move=offset=>run(async()=>{
            if(selection()?.entry?.key!==g.key)throw Error('Source changed');
            const next=await req('archive-page',{view_id:v.view_id,start:offset});
            if(selection()?.entry?.key===g.key&&panel.isConnected)show(next);
        });
        const prev=button('Previous',()=>move(v.previous)),next=button('Next',()=>move(v.next));
        prev.disabled=v.previous===null;next.disabled=v.next===null;
        panel.append(prev,next,button('Close files',()=>run(async()=>{
            await req('archive-close',{view_id:v.view_id});panel.remove();
        })));
    }
    show(page);
}
async function changeFolderView(op,body){
    try{
        const reply=await req(op,body);
        caps.folder_view=reply.folder_view;
        result(reply);
    }catch(error){
        try{caps=await req('capabilities');}catch{}
        throw error;
    }finally{renderLibrary();}
}
function showDetails(sel){
    const out=$('source-details');out.replaceChildren();
    if(caps.folder_view){
        const view=caps.folder_view;
        out.append(node('h3',view.title_id),node('p',view.confirmed?'Read-only folder mounted':'Folder mount unconfirmed'),
            node('p',view.target),button('Unmount folder',()=>run(()=>changeFolderView('unmount-folder',
                {ticket:view.ticket,confirm:'unmount-read-only'}))));
        return;
    }
    if(!sel){out.append(node('h3','Choose a title'));return;}
    const {group,entry:g}=sel;
    out.append(node('h3',group.name),node('p',group.title_id||'Unverified title ID'),node('h3','Source for settings'));
    for(const source of group.sources){
        const label=node('label',''),radio=document.createElement('input');radio.type='radio';radio.name='rc3-source';radio.checked=source.key===selectedKey;
        radio.onchange=()=>{if(!selectSource(source))radio.checked=false;};label.className='rc3-source';
        const desc=node('span',sourceLabel(source)+' · '+packageLabel(source)+' · '+(source.path||source.source_key||source.name));
        label.append(radio,desc);out.append(label);
    }
    if(!g){out.append(node('p','Previously selected source is no longer available. Select a current source.'));return;}
    if(group.title_id){
        const line=node('p','');line.className='installation-state';line.setAttribute('role','status');out.append(line);
        const evidence=node('pre','');evidence.className='selected-home-evidence';
        out.append(button('Game settings',()=>run(()=>sharedProfile(g))),button('Home diagnostics',()=>run(()=>homeStatus(group.title_id))),evidence);
    }
    if(caps.title_preparation&&g.format==='Package')out.append(packageCheckButton(g));
    if(g.source==='network'&&g.format==='Package'){
        out.append(node('p',networkPackageText(g)));
        addPackageCopy(out,g);
        offerLocalPackages(out,g,group.sources);
        if(group.title_id){
            const launch=button('Launch installed title',()=>{if(!launch.disabled)return launchSelectedTitle(g,group.title_id);});
            launch.className+=' standard-launch';out.append(launch);
        }
        paintSelectedHome();return;
    }
    if((g.source==='network'&&g.format!=='Package')||(g.source==='local'&&g.packed_archive)){
        if(caps.title_preparation)out.append(preparationButton(g));
        out.append(readerButton(g));
        if(!mountedTitle&&validTitle(group.title_id))out.append(checkedReaderButton(g));
    }
    if(caps.direct_reader&&g.source==='local'&&g.packed_archive&&!mountedTitle){
        if(storageClass(g)==='ssd')out.append(node('p','SSD Direct · Uses the shared read map and RAM without a disk cache.'));
        else out.append(button('Open without disk cache',()=>run(async()=>{
            if(selection()?.entry?.key!==g.key)throw Error('Source changed');
            await openTitleReader(g,null,true);
        })));
    }
    if(caps.dual_reader&&group.title_id&&!mountedTitle&&(g.source==='network'||g.packed_archive)){
        for(const other of group.sources){
            if(g.source===other.source)continue;
            const local=g.source==='local'?g:other,network=g.source==='network'?g:other;
            if(!local.packed_archive||network.format==='Package')continue;
            if(caps.title_preparation)out.append(preparationButton(network,local,'Prepare DUAL · '+(g===local?network.path:local.source_key)));
            const pair=button('Open DUAL · '+(g===local?network.path:local.source_key),()=>run(async()=>{
                if(selection()?.entry?.key!==g.key)throw Error('Source changed');
                await openTitleReader(network,local);
            }));
            pair.disabled=!ready||!caps.title_reader;out.append(pair);
            if(caps.adaptive_network&&storageClass(local)==='usb'){
                const fill=button('Adaptive Network · USB → SSD · '+local.source_key,()=>run(async()=>{
                    if(selection()?.entry?.key!==g.key)throw Error('Source changed');
                    await openTitleReader(network,local,false,true);
                }));
                fill.disabled=pair.disabled;out.append(fill);
            }
        }
    }
    if(caps.archive_catalogue_view&&(g.source==='network'||(g.source==='local'&&g.packed_archive))){
        out.append(button('Browse archive files',()=>run(()=>browseArchive(g))));
    }
    if(g.source==='network'){
        const stage=force=>run(async()=>{if(selection()?.entry?.key!==g.key)throw Error('Source changed');return stageNetwork(g,force);});
        const verify=button('Verify read map',()=>stage(false)),rebuild=button('Rebuild read map',()=>stage(true));
        verify.disabled=!!mountedTitle||!caps.read_map_maintenance;rebuild.disabled=!!mountedTitle||!caps.read_map_maintenance;
        out.append(verify,rebuild,
            button('Network settings',()=>{openView('drive');$('bn-home-title').value=group.title_id||'';}));
    }
    if(g.source==='local'&&g.packed_archive){
        if(caps.read_map_maintenance&&!mountedTitle){
            const check=force=>run(async()=>{
                if(selection()?.entry?.key!==g.key)throw Error('Source changed');
                return maintainMap({source:'local',generation:localGeneration,source_key:g.source_key},force);
            });
            out.append(button('Verify read map',()=>check(false)),button('Rebuild read map',()=>check(true)));
        }
        const stage=force=>run(async()=>{if(selection()?.entry?.key!==g.key)throw Error('Source changed');result(await req('local-stage',{source_key:g.source_key,generation:localGeneration,force}));});
        const verify=button('Verify archive index',()=>stage(false)),rebuild=button('Reset block cache',()=>{if(confirm('Reset private cached block availability for this archive?'))stage(true);});
        rebuild.disabled=!caps.local_rebuild_cache;
        rebuild.title=rebuild.disabled?'Private title cache is offline':'Clear cached availability without deleting archive data';
        out.append(verify,rebuild);
    }
    if(group.title_id&&g.source==='local'&&g.format==='Folder'&&caps.folder_mount&&g.directory_ready){
        const gen=localGeneration;
        out.append(button('Mount folder read-only',()=>run(async()=>{
            if(gen!==localGeneration||selection()?.entry?.key!==g.key)throw Error('Refresh folder selection');
            if(!confirm('Mount '+group.title_id+' in a private read-only folder? This does not register or launch the title.'))return;
            await changeFolderView('mount-folder',{generation:gen,source_key:g.source_key,title_id:group.title_id,confirm:'mount-read-only'});
        })));
    }
    if(group.title_id&&g.source==='local'&&g.format==='Folder'&&caps.directory_registration){
        if(g.directory_ready===true){
            const register=button('Register folder on Home',()=>run(async()=>{
                if(selection()?.entry?.key!==g.key)throw Error('Source changed');
                const generation=localGeneration;
                if(!confirm('Register '+group.title_id+' from '+g.source_key+' with the PS5 installation service? Keep the source available.'))return;
                const reply=await submitStandard('register-folder',{generation,source_key:g.source_key,title_id:group.title_id,confirm:'register-local-folder'});
                homeEvidence.delete(group.title_id);paintSelectedHome();result(reply);
                return trackInstallation(group.title_id,reply);
            }));
            register.className+=' standard-register';out.append(register);addWorkflow(out,g,group.title_id,true);
        }else out.append(node('p','Home registration requires an extracted folder named '+group.title_id+' with eboot.bin and matching sce_sys/param.json.'));
    }
    if(g.source==='local'&&g.format==='Package'){
        const detail=!g.header_readable?'Package header unreadable. Check the file and rescan.':
            !group.title_id?'No valid title ID in the package header. Installation unavailable.':
            'Header readable. The PS5 installation service determines compatibility.';
        out.append(node('p',packageLabel(g)+' · '+detail));
    }
    if(group.title_id&&g.source==='local'&&g.format==='Package'&&g.header_readable===true){
        const install=button('Install local package',()=>{
            if(install.disabled||busy||!confirm('Request OS installation of '+group.title_id+' from the selected local '+packageLabel(g)+' file?'))return;
            return run(async()=>{
                if(selection()?.entry?.key!==g.key)throw Error('Source changed');
                const generation=localGeneration;
                standardActionsAvailable=false;homeEvidence.delete(group.title_id);paintSelectedHome();
                const reply=await submitStandard('install',{title_id:group.title_id,source_key:g.source_key,generation,confirm:'install-selected-package'});
                homeEvidence.delete(group.title_id);result(reply);
                return trackInstallation(group.title_id,reply);
            });
        });install.className+=' standard-install';out.append(install);addWorkflow(out,g,group.title_id,false);
    }
    if(group.title_id){
        const launch=button('Launch installed title',()=>{if(!launch.disabled)return launchSelectedTitle(g,group.title_id);});
        launch.className+=' standard-launch';out.append(launch);
    }
    if((g.source==='network'||g.packed_archive)&&!caps.native_mount)out.append(node('p','Native registration of packed or network sources is not connected.'));
    paintSelectedHome();
}
async function sharedProfile(g){
    const s=selection();if(!s?.group.title_id||s.entry?.key!==sourceKey(g))throw Error('Select a current title source');
    const id=s.group.title_id,key=s.entry.key;
    if(profileDirty)return;
    const p=await req('title-profile',{title_id:id,action:'get'});
    if(selection()?.entry?.key!==key)return;
    const out=$('source-details');out.querySelector('.shared-title-profile')?.remove();
    const form=document.createElement('div');form.className='panel shared-title-profile';
    form.append(node('h3','Title profile · '+id));
    const flags=['Automatic source selection','Reconnect','Dual RAM','Learning','Manual assistance','Local baseline','Server assistance'];
    const checks=flags.map((f,i)=>{const label=node('label',f+' '),b=document.createElement('input');b.type='checkbox';b.checked=p.engine_flags[i]==='1';b.onchange=()=>{profileDirty=true;};label.append(b);form.append(label);return b;});
    const ssdLabel=node('label','SSD Learning '),ssd=document.createElement('input');
    ssd.type='checkbox';ssd.checked=p.ssd_learning===true;ssd.onchange=()=>{profileDirty=true;};
    ssdLabel.append(ssd);form.append(ssdLabel,node('p','SSD Direct only. Remember frequently requested blocks for this revision without filling the disk cache. Takes effect on next open.'));
    const label=node('label','Desired PlayGo '),pg=document.createElement('input');pg.type='checkbox';pg.checked=p.playgo;pg.onchange=()=>{profileDirty=true;};label.append(pg);form.append(label);
    form.append(button('Save profile',()=>run(async()=>{if(selection()?.entry?.key!==key)throw Error('Source changed');
        await req('title-profile',{title_id:id,action:'save',engine_flags:checks.map(b=>b.checked?'1':'0').join(''),playgo:pg.checked,ssd_learning:ssd.checked});
        profileDirty=false;homeEvidence.delete(id);form.remove();paintSelectedHome();})),button('Cancel',()=>{profileDirty=false;form.remove();}));out.append(form);
}
function acceptCatalogue(v){
    games=v.games||[];catalogueGeneration=v.generation??null;installedRows=[];homeEvidence.clear();
    $('bn-count').textContent=String(games.length);
    $('bn-installed-count').textContent='Unverified';
    $('bn-installed').textContent='Catalogue refreshed. Use Refresh installed to query native presence.';
    const packages=games.filter(g=>g.format==='Package').length;
    const support={available:packages+' package(s)',truncated:packages+' package(s) · partial list',
        unsupported:'Archive browsing only · server has no package catalogue',unavailable:'Package catalogue unavailable'};
    networkStatus(['Network connected',v.server_version,games.length+' source(s)',support[v.package_catalogue],
        v.packages_skipped?v.packages_skipped+' package(s) skipped':''].filter(Boolean).join(' · '));
    const folders=renderFolders(v.folders||[]);
    render();
    return folders;
}
async function refreshCatalogue(){
    if(!savedConfig?.enabled){invalidateCatalogue();networkStatus('Network disabled. Local library available.');return;}
    const v=await req('catalogue');
    if(v.available===false){invalidateCatalogue();networkStatus('Local library available. Use Rescan or Browse to check the network.');return;}
    acceptCatalogue(v);
}
async function refreshLibrary(){
    installedRows=[];$('bn-installed-count').textContent='—';$('bn-installed').textContent='Refresh installed titles after scanning sources.';
    try{
        const v=await req('library');
        const offline=v.offline_roots||[];
        localScanNote=offline.length?' · Storage unavailable: '+offline.join(', ')+' · Reconnect and rescan':
            !v.available?' · '+(v.message||'No local storage configured'):v.complete===false?' · Partial local scan':'';
        localItems=v.items||[];localGeneration=v.generation??null;homeEvidence.clear();renderLibrary();homeChoices();paintSelectedHome();

    }catch(e){
        localScanNote=' · Local scan failed';
        localItems=[];localGeneration=null;homeEvidence.clear();renderLibrary();homeChoices();paintSelectedHome();
        throw e;
    }
}
async function refreshEngine(){
    const v=await req('engine-status');
    updateMounted(v.mounted_title);render();
    installationJob=v.installation??null;launchJob=v.external_launch??null;followUp=v.follow_up??null;
    standardActionsAvailable=v.standard_actions_available===true;installRecoveryReady=v.install_recovery_ready===true;paintSelectedHome();
    // Source diagnostics can fail independently of Home and reader tracking.
    const sources=await req('source-status'),roots=await req('local-roots'),learning=await req('learning-status'),limits=await req('engine-limits'),defaults=await req('settings');
    const launch=v.external_launch;
    $('engine-note').textContent=v.active_workers+' active workers · '+v.bottleneck+
        (launch?' · '+launch.title_id+' · '+(launchLabels[launch.outcome]||'Launch state unknown'):'');
    $('system-env').textContent=v.environment;$('system-explain').textContent='Connected application Controller';
    $('system-generation').textContent=String(v.generation);$('system-sources').textContent=String(v.network_sources);
    $('system-modules').textContent='Native modules unverified';
    const manual=v.manually_paused===true;
    const adv=$('kraken-engine-settings');adv.replaceChildren(node('p',manual?'Maintenance manually paused':(v.maintenance_blocked??sources.maintenance_blocked)?'Maintenance temporarily blocked by application activity':'Maintenance available'),
        button(manual?'Resume maintenance':'Pause maintenance',()=>run(async()=>{await req('maintenance-pause',{paused:!manual});await refreshEngine();})),
        node('pre',JSON.stringify({active_workers:v.active_workers,ram_used:v.ram_used,ram_capacity:v.ram_capacity,remaining_write_budget:v.remaining_write_budget,learning:v.learning},null,2)));
    adv.append(node('h3','Controller limits (effective)'),node('pre',JSON.stringify(limits,null,2)),
        node('p','The application owner controls hard memory, disk and write-budget limits.'));
    const readerDefaults=document.createElement('div');readerDefaults.className='setting-grid';
    const fields=[['workers','Network reader lanes',1,8],['ram_mib','RAM preference (MiB)',32,512],
        ['cache_limit_mib','Private cache limit (MiB)',32,4096],['timeout_sec','Socket timeout (seconds)',1,60],
        ['prefetch','Prefetch preference'],['reconnect','Reconnect preference']];
    const inputs=fields.map(([key,label,min,max])=>{
        const wrap=document.createElement('div');wrap.className='setting-field';
        const l=node('label',label),input=document.createElement('input');input.type=min===undefined?'checkbox':'number';
        if(input.type==='checkbox')input.checked=defaults[key]===true;
        else{input.min=String(min);input.max=String(max);input.step='1';input.value=String(defaults[key]);}
        l.append(input);wrap.append(l);readerDefaults.append(wrap);return {key,input,min,max};
    });
    const saveDefaults=button('Save reader defaults',()=>run(async()=>{
        if(scope(read())!==scope(savedConfig))throw Error('Save or discard unsaved Network Settings first.');
        const patch={};
        for(const {key,input,min,max} of inputs){
            if(input.type==='checkbox')patch[key]=input.checked;
            else{const n=Number(input.value);if(!Number.isInteger(n)||n<min||n>max)throw Error('Invalid '+key);patch[key]=n;}
        }
        const before=scope(savedConfig),next=await req('settings',patch);apply(next);
        if(before!==scope(next))invalidateCatalogue();await refreshEngine();
    }));
    saveDefaults.disabled=v.preview_open;
    adv.append(node('h3','Network reader defaults'),readerDefaults,saveDefaults,
        node('p','Same settings as Network Settings; applied at the next reader preparation within owner limits. Title preferences may override them.'));
    adv.append(node('h3','Scan Paths'));
    const rootEditor=document.createElement('div');rootEditor.className='scan-root-editor';
    const checks=(roots.allowed_roots||[]).map(path=>{
        const label=node('label',' '+path),check=document.createElement('input');check.type='checkbox';check.checked=roots.roots.includes(path);
        label.prepend(check);rootEditor.append(label,document.createElement('br'));return {path,check};
    });
    const saveRoots=button('Save scan paths',()=>run(async()=>{
        if(!allowSelection())return;
        await req('local-roots',{roots:checks.filter(r=>r.check.checked).map(r=>r.path)});
        caps=await req('capabilities');
        profileDirty=false;localItems=[];localGeneration=null;await refreshLibrary();await installed();await refreshEngine();
    }));
    saveRoots.disabled=!roots.editable||sources.maintenance_blocked||v.preview_open;
    rootEditor.append(saveRoots,node('p','Only owner-authorized directories may be enabled. Existing source files are never removed.'));
    adv.append(rootEditor,node('h3','Verified reader / SSD cache'),node('pre',JSON.stringify(sources,null,2)),node('h3','Learning'));
    if(learning.owner){
        adv.append(node('p','Learning · '+learningOwner(learning.owner)));
        if(learning.owner.startsWith('server'))adv.append(node('p',sources.server_assistance_enabled?
            'Server selects SSD candidates. PS5 checks data, capacity and write budget.':'Server learns LAN reads. SSD suggestions are inactive for this reader.'));
    }
    if(learning.usage&&learning.report){
        const {frequent,cache_candidates:slow}=learning.usage;
        adv.append(node('p',learning.persistent_network_profile?'Saved by archive revision on reader close.':'Session only.'),
            node('h4','Most requested blocks'));
        if(!frequent.length)adv.append(node('p','No repeated requests yet.'));
        for(const row of frequent)adv.append(node('p','Block '+row.block+' · '+row.requests+' requests'+
            (row.likely_next==null?'':' · likely next '+row.likely_next)));
        adv.append(node('h4','SSD cache candidates'));
        if(!slow.length)adv.append(node('p','No repeated source delays yet.'));
        for(const row of slow)adv.append(node('p','Block '+row.block+' · slow reads · local '+row.local_slow+' · LAN '+row.lan_slow));
    }
    adv.append(node('pre',JSON.stringify(learning.report??null,null,2)));
    const checkpoint=button('Save Learning checkpoint',()=>run(async()=>{result(await req('learning-checkpoint',{}));await refreshEngine();}));
    checkpoint.disabled=!learning.persistent_network_profile||sources.maintenance_blocked;
    const clearRam=button('Clear RAM cache',()=>run(async()=>{if(!confirm('Clear volatile RAM cache only?'))return;result(await req('clear-ram',{confirm:'clear-ram'}));await refreshEngine();}));
    clearRam.disabled=sources.maintenance_blocked||v.preview_open;
    const assistance=button(sources.server_assistance_enabled?'Disable baseline assistance':'Enable baseline assistance',()=>run(async()=>{
        result(await req('assistance-baseline',{enabled:!sources.server_assistance_enabled}));await refreshEngine();
    }));
    assistance.disabled=sources.maintenance_blocked||v.preview_open;
    const step=button('Process one queued assistance block',()=>run(async()=>{
        result(await req('assistance-step',{}));await refreshEngine();
    }));
    step.disabled=!sources.idle_ssd_allowed||sources.maintenance_blocked||!sources.server_assistance_enabled||!sources.advice_pending;
    adv.append(node('h3','SSD assistance'),
        node('p',sources.idle_ssd_allowed?'Idle writes allowed. Enable Server assistance in the title profile before opening a network or DUAL reader.':
            'Idle writes off. In MONKEY-MANAGEMENT-2, add ssd-assistance=idle after the duration and before library paths. Restart management to apply.'),
        assistance,step,
        node('p','Baseline is session-only; title profile controls subsequent network sessions. Only existing verified queued advice is processed. Owner write permissions, capacity and ledger still apply.'),
        checkpoint,clearRam,button('Network reader settings',()=>openView('drive')));
    const sys=$('monkey-system-tools'),log=node('pre','');log.hidden=true;
    const stop=button('Stop Monkey Mount',()=>{
        if(!ready||stop.disabled||!confirm('Stop Monkey Mount management only? The PS5 and other applications stay running.'))return;
        return run(async()=>{
            const response=await req('management-stop',{confirm:'stop-management'});
            if(response.accepted!==true||response.state!=='stopping')throw Error('Management stop not accepted');
            ready=false;standardActionsAvailable=false;controls();paintSelectedHome();stop.disabled=true;
            $('engine-state').textContent='Stopping';
            $('engine-note').textContent='Stop accepted. Reload after starting the new ELF.';
            sys.replaceChildren(node('p','Management stop accepted. The PS5 remains running.'),node('pre',JSON.stringify(response,null,2)));
            result(response);
        });
    });
    stop.disabled=!caps.management_stop||v.management_stop_available!==true;
    stop.title=stop.disabled?'Owned operation or reader active, or stop unsupported':'Close management and release its port';
    sys.replaceChildren(node('pre',JSON.stringify({...v,source_status:sources,learning_status:learning,engine_limits:limits},null,2)),
        button('Refresh diagnostics',()=>run(refreshEngine)),button('Read management log',()=>run(async()=>{
            log.textContent=JSON.stringify(await req('logs'),null,2);log.hidden=false;
        })),stop,log);
}
async function refreshModules(){
    const v=await req('modules');$('module-count').textContent=String(v.components.length)+' listed';
    $('ampr-count').textContent='Unverified';$('inject-count').textContent='Not measured';
    const out=$('module-list');out.replaceChildren();
    if(v.plugin_storage){
        const storage=v.plugin_storage,card=document.createElement('div');card.className='panel';
        card.append(node('h3','SSD plugins · '+storage.slots+' slots'),node('p',storage.directory),
            node('p','Storage '+storage.status+' · Optional files only. Plugin loading is disabled.'));
        const inspect=button('Inspect plugin files',()=>run(async()=>{
            const info=await req('plugin-files');
            card.querySelector('pre')?.remove();
            card.append(node('pre',!info.available?'Storage unavailable':!info.files.length?'No plugins installed':
                info.files.map(f=>f.name+' · '+f.bytes+' bytes · SHA-256 '+f.sha256).join('\n')));
        }));
        inspect.disabled=storage.status!=='ready';card.append(inspect);out.append(card);
    }
    for(const m of v.components){
        const row=document.createElement('div');row.className='panel';row.append(node('h3',m.name),node('p',m.status));
        const {name,status,...evidence}=m;if(Object.keys(evidence).length)row.append(node('pre',JSON.stringify(evidence,null,2)));out.append(row);
    }
    const files=document.createElement('div');files.className='panel';
    files.append(node('h3','Optional component files'),node('p','Explicit read-only fingerprint inventory of private components directory; not proof of loading or compatibility.'),
        button('Inspect component files',()=>run(async()=>{
            const info=await req('component-files');const pre=node('pre',JSON.stringify(info,null,2));
            files.querySelector('pre')?.remove();files.append(pre);
        })));
    out.append(files,button('Advanced Settings',()=>openView('advanced')));
    const sel=selection();
    if(sel?.entry&&sel.group.title_id)out.append(button('Selected title settings',()=>run(async()=>{openView('library',false);await sharedProfile(sel.entry);})));
}
async function refreshPage(){
    if(currentView==='library')renderLibrary();
    if(currentView==='drive'){homeChoices();paintSelectedHome();if(caps.runtime_log)await readerHealth();}
    if(currentView==='advanced'||currentView==='system')await refreshEngine();
    if(currentView==='modules')await refreshModules();
}
document.querySelectorAll('[data-view]').forEach(e=>e.onclick=()=>openView(e.dataset.view));
$('search').oninput=renderLibrary;$('format-filter').onchange=()=>{
    renderLibrary();
    if(ready&&$('format-filter').value==='installed')return run(installed);
};
$('local-only').onclick=()=>run(async()=>{
    if(!ready||mountedTitle||!allowSelection())return false;
    if(!savedConfig?.enabled){openView('drive',false);return;}
    const v=await req('settings',{enabled:false});
    apply(v);profileDirty=false;
    $('format-filter').value='all';
    if(selection()?.entry?.source==='network'){selectedKey=null;selectedGroup=null;}
    invalidateCatalogue();
    networkStatus('Local only · USB and internal storage. Network disabled.');
    await refreshLibrary();await installed();
    result('Local only. Saved server settings retained.');
});
$('rescan').onclick=()=>run(async()=>{
    if(!allowSelection())return;profileDirty=false;
    const errors=[];await attempt('Local library',refreshLibrary,errors);
    const localFilter=['local','usb','ssd','other','local-packages'].includes($('format-filter').value);
    let unavailable=false;
    if(savedConfig?.enabled&&!mountedTitle&&!localFilter){
        try{await scan();}catch{unavailable=true;}
    }
    await attempt('Installed titles',installed,errors);
    await attempt('Application status',refreshEngine,errors);
    if(currentView!=='advanced'&&currentView!=='system')await attempt('Page',refreshPage,errors);
    if(errors.length)throw Error(errors.join(' · '));
    if(unavailable){
        message('Local scan complete. Network unavailable.');
        $('bn-progress-title').textContent='Local scan complete';$('bn-progress').value=100;
        return false;
    }
});
$('check-home-journal').onclick=()=>run(async()=>{const v=await req('engine-status');$('home-journal-result').textContent=JSON.stringify({home_state:v.home_state,home_ownership:v.home_ownership,native_activity:v.native_activity,installation_recovery_ready:v.install_recovery_ready===true,installation:v.installation??null,external_launch:v.external_launch??null,standard_actions_available:v.standard_actions_available===true,home_registry_verified:false},null,2);});
$('dialog-close').onclick=()=>{$('dialog-layer').setAttribute('aria-hidden','true');};
for(const id of ['launch-active','unmount','recover'])if($(id)){$(id).disabled=true;$(id).title='Native service unavailable';}
controls();renderLibrary();
run(initialize);
