// Host browser navigation contract; no native console integration.
const assert=require('node:assert/strict');
const fs=require('node:fs'),path=require('node:path');
const src=fs.readFileSync(path.join(__dirname,'../tools/rc8_host_ui.js'),'utf8');
const start=src.indexOf('function hostPadEdges('),end=src.indexOf('function initHostGamepad(',start);
assert(start>=0&&end>start);
const make=new Function('document','$','getComputedStyle','views','openView','closeProfile','isBusy',
    'let busy=isBusy();'+src.slice(start,end)+';return {hostPadEdges,hostPadAction,hostPadMove};');
let modal=false,closed=0,view='library',clicks=0;
function control(disabled=false,visible=true){
    return {getBoundingClientRect:()=>({width:visible?10:0,height:10}),
        matches:s=>s.startsWith(':disabled')?disabled:true,
        focus(){doc.activeElement=this;},click(){clicks++;}};
}
const a=control(),b=control(true),c=control(false,false),d=control();
const panel={classList:{contains:()=>modal},querySelectorAll:()=>[d],contains:e=>e===d};
const doc={activeElement:a,querySelectorAll:()=>[a,b,c,d],querySelector:()=>({id:'view-'+view})};
const h=make(doc,()=>panel,()=>({visibility:'visible'}),{library:1,drive:1},
    v=>{view=v;},()=>{modal=false;closed++;},()=>false);
function pad(keys=[],id='controller',mapping='standard'){
    return {index:0,id,mapping,buttons:Array.from({length:16},(_,i)=>({pressed:keys.includes(i)}))};
}
let s=h.hostPadEdges(pad([0]),null);assert.deepEqual(s.edges,[]);
s=h.hostPadEdges(pad([0]),s.next);assert.deepEqual(s.edges,[]);
s=h.hostPadEdges(pad(),s.next);assert.deepEqual(s.edges,[]);
s=h.hostPadEdges(pad([0,13]),s.next);assert.deepEqual(s.edges,[0,13]);
assert.deepEqual(h.hostPadEdges(pad([0],'replacement'),s.next).edges,[]);
assert.deepEqual(h.hostPadEdges(pad([0],'other',''),s.next),{next:null,edges:[]});
assert.deepEqual(h.hostPadEdges(null,s.next),{next:null,edges:[]});
h.hostPadAction(13);assert.equal(doc.activeElement,d);
h.hostPadAction(13);assert.equal(doc.activeElement,a);
doc.activeElement=b;h.hostPadAction(0);assert.equal(clicks,0);
doc.activeElement=a;h.hostPadAction(0);assert.equal(clicks,1);
modal=true;h.hostPadAction(0);assert.equal(clicks,1);
h.hostPadAction(5);assert.equal(view,'library');
h.hostPadAction(13);assert.equal(doc.activeElement,d);
h.hostPadAction(1);assert.equal(closed,1);
h.hostPadAction(5);assert.equal(view,'drive');
const locked=make(doc,()=>panel,()=>({visibility:'visible'}),{library:1,drive:1},
    ()=>{throw Error('busy view change');},()=>{},()=>true);
locked.hostPadAction(0);locked.hostPadAction(5);assert.equal(clicks,1);
console.log('Standard gamepad navigation contracts passed (mock browser, not console)');
