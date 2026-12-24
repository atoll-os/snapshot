// SPDX-FileCopyrightText: 2026 The Atoll authors
// SPDX-License-Identifier: GPL-3.0-or-later
// drive.js STEP...: input and screenshots through mutter's RemoteDesktop/ScreenCast on the private bus
//  click X Y | tdown N X Y | tmove N X Y | tup N | swipe X1 Y1 X2 Y2 MS | pinch CX CY R1 R2 MS | key SYM | key2 MODIFIER SYM | wait MS | shot FILE | sh CMD
import Gio from 'gi://Gio'; import GLib from 'gi://GLib';
const RD='org.gnome.Mutter.RemoteDesktop', SC='org.gnome.Mutter.ScreenCast', BTN=0x110;
const bus=Gio.bus_get_sync(Gio.BusType.SESSION,null);
const call=(d,p,i,m,a,t=null)=>bus.call_sync(d,p,i,m,a,t&&GLib.VariantType.new(t),0,10000,null);
const ctx=GLib.MainContext.default();
const run=ms=>{const e=GLib.get_monotonic_time()+ms*1000;while(GLib.get_monotonic_time()<e){ctx.iteration(false);GLib.usleep(2000);}};
const V=(s,v)=>new GLib.Variant(s,v);
const session=call(RD,'/org/gnome/Mutter/RemoteDesktop',RD,'CreateSession',null,'(o)').deepUnpack()[0];
const sid=call(RD,session,'org.freedesktop.DBus.Properties','Get',V('(ss)',[`${RD}.Session`,'SessionId']),'(v)').deepUnpack()[0].deepUnpack();
const cast=call(SC,'/org/gnome/Mutter/ScreenCast',SC,'CreateSession',V('(a{sv})',[{'remote-desktop-session-id':V('s',sid)}]),'(o)').deepUnpack()[0];
const stream=call(SC,cast,`${SC}.Session`,'RecordMonitor',V('(sa{sv})',['Meta-0',{}]),'(o)').deepUnpack()[0];
let node=0;
bus.signal_subscribe(SC,`${SC}.Stream`,'PipeWireStreamAdded',stream,null,0,(c,s,p,i,n,v)=>{node=v.deepUnpack()[0];});
call(RD,session,`${RD}.Session`,'Start',null);
for(let i=0;i<100&&!node;i++)run(50);
const n=(m,s,v)=>call(RD,session,`${RD}.Session`,m,V(s,v));
const td=(i,x,y)=>n('NotifyTouchDown','(sudd)',[stream,i,x,y]), tm=(i,x,y)=>n('NotifyTouchMotion','(sudd)',[stream,i,x,y]), tu=i=>n('NotifyTouchUp','(u)',[i]);
const s=ARGV.slice(); const num=()=>Number(s.shift());
while(s.length){const c=s.shift();
 if(c==='click'){const x=num(),y=num();n('NotifyPointerMotionAbsolute','(sdd)',[stream,x-1,y]);run(50);n('NotifyPointerMotionRelative','(dd)',[1,0]);run(100);n('NotifyPointerButton','(ib)',[BTN,true]);run(50);n('NotifyPointerButton','(ib)',[BTN,false]);run(300);}
 else if(c==='tdown'){const i=num(),x=num(),y=num();td(i,x,y);run(20);}
 else if(c==='tmove'){const i=num(),x=num(),y=num();tm(i,x,y);run(20);}
 else if(c==='tup'){tu(num());run(20);}
 else if(c==='tap'){const x=num(),y=num();td(0,x,y);run(50);tu(0);run(300);}
 else if(c==='swipe'){const[a,b,x,y,ms]=[num(),num(),num(),num(),num()];td(0,a,b);const k=Math.max(4,ms/16|0);for(let i=1;i<=k;i++){tm(0,a+(x-a)*i/k,b+(y-b)*i/k);run(ms/k);}tu(0);run(400);}
 else if(c==='pinch'){const[x,y,r1,r2,ms]=[num(),num(),num(),num(),num()];td(0,x-r1,y);td(1,x+r1,y);run(30);const k=Math.max(4,ms/16|0);for(let i=1;i<=k;i++){const r=r1+(r2-r1)*i/k;tm(0,x-r,y);tm(1,x+r,y);run(ms/k);}tu(0);tu(1);run(400);}
 else if(c==='key'){const k=num();n('NotifyKeyboardKeysym','(ub)',[k,true]);run(30);n('NotifyKeyboardKeysym','(ub)',[k,false]);run(300);}
 else if(c==='key2'){const a=num(),b=num();n('NotifyKeyboardKeysym','(ub)',[a,true]);run(20);n('NotifyKeyboardKeysym','(ub)',[b,true]);run(20);n('NotifyKeyboardKeysym','(ub)',[b,false]);n('NotifyKeyboardKeysym','(ub)',[a,false]);run(300);}
 else if(c==='wait')run(num());
 else if(c==='shot'){const f=s.shift();const p=Gio.Subprocess.new(['gst-launch-1.0','-q','pipewiresrc',`path=${node}`,'num-buffers=3','always-copy=true','keepalive-time=100','!','videoconvert','!','pngenc','snapshot=false','!','multifilesink',`location=${f}`],Gio.SubprocessFlags.STDERR_SILENCE);let done=false;p.wait_async(null,()=>done=true);const e=GLib.get_monotonic_time()+8e6;while(!done&&GLib.get_monotonic_time()<e)run(20);if(!done){printerr('shot timeout');p.force_exit();}}
 else if(c==='sh'){const p=Gio.Subprocess.new(['sh','-c',s.shift()],0);let d=false;p.wait_async(null,()=>d=true);while(!d)run(10);}
 else{printerr('unknown '+c);imports.system.exit(2);}
}
call(RD,session,`${RD}.Session`,'Stop',null);
