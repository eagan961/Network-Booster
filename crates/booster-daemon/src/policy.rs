use booster_core::*;
use std::{collections::{HashMap,HashSet},time::Instant};
#[derive(Default)]
struct Usage {classifier:Classifier,rx:u64,tx:u64}
pub struct Engine {
 started:Instant,last:Instant,interface:Option<String>,peak:u64,base_rtt:Option<f64>,busy_until:u64,
 apps:HashMap<String,Usage>,sample:Sample,pub snapshot:Snapshot,
}
impl Default for Engine{fn default()->Self{let now=Instant::now();Self{started:now,last:now,interface:None,peak:0,base_rtt:None,busy_until:0,apps:HashMap::new(),sample:Sample::default(),snapshot:Snapshot::default()}}}
impl Engine {
 pub fn observe(&mut self,s:Sample,c:&Config,unix:u64){
 let now=self.started.elapsed().as_secs();let elapsed=self.last.elapsed().as_secs_f64();self.last=Instant::now();
 if self.interface!=s.interface || elapsed>30.{self.interface=s.interface.clone();self.peak=0;self.base_rtt=None;self.busy_until=0;}
 self.peak=self.peak.max(s.tx_bps);
 if let Some(r)=s.rtt_ms.filter(|v|v.is_finite() && *v>0.){self.base_rtt=Some(self.base_rtt.map_or(r,|base|(base*1.002).min(r)));}
 let near=if c.settings.upload_kbit>0{s.tx_bps.saturating_mul(8)>=u64::from(c.settings.upload_kbit)*800}else{c.settings.estimate && self.peak>=32_000 && s.tx_bps>=self.peak*3/4 && s.rtt_ms.zip(self.base_rtt).is_some_and(|(r,b)|r>b+12. && r>b*1.4)};
 if near {self.busy_until=now+15;}
 self.snapshot.congested=now<self.busy_until;
 let mut alive=HashSet::new();
 self.snapshot.apps=s.apps.iter().map(|a|{
 alive.insert(&a.id);let usage=self.apps.entry(a.id.clone()).or_default();if elapsed<30.{usage.rx=usage.rx.saturating_add((a.rx_bps.unwrap_or(0) as f64*elapsed) as u64);usage.tx=usage.tx.saturating_add((a.tx_bps.unwrap_or(0) as f64*elapsed) as u64);}
 let (auto,reason)=usage.classifier.update(a,now,c.settings.cooldown_secs);
 App{id:a.id.clone(),name:a.name.clone(),pids:a.pids.clone(),rx_bps:a.rx_bps,tx_bps:a.tx_bps,auto,reason,connections:a.flows.len(),rx_bytes:usage.rx,tx_bytes:usage.tx,..App::default()}
 }).collect();
 self.apps.retain(|id,_|alive.contains(id));
 let snap=&mut self.snapshot;snap.interface=s.interface.clone();snap.rx_bps=s.rx_bps;snap.tx_bps=s.tx_bps;snap.rtt_ms=s.rtt_ms;snap.warnings.clone_from(&s.warnings);
 if snap.history.len()>=300 {snap.history.remove(0);}
 snap.history.push(Point{unix,rx_bps:s.rx_bps,tx_bps:s.tx_bps,rtt_ms:s.rtt_ms});
 self.sample=s;
 }
 pub fn apply(&mut self,c:&Config)->Vec<Rule>{
 let s=&mut self.snapshot;s.settings=c.settings.clone();s.mode=c.mode;
 let mut rules=Vec::new();
 for (app,obs) in s.apps.iter_mut().zip(&self.sample.apps){
 app.manual=c.preferences.get(&app.id).copied();app.effective=effective(c.mode,app.manual,app.auto);
 if app.effective!=Priority::Normal {rules.extend(obs.flows.iter().map(|f|Rule{src:f.src,dst:f.dst,udp:f.udp,cookie:f.cookie,priority:app.effective}));}
 }
 rules.sort_unstable();rules.dedup();rules
 }
 pub fn rate(&self,c:&Config)->u32{if c.settings.upload_kbit!=0{return c.settings.upload_kbit} if !c.settings.estimate{return 0} ((self.peak.saturating_mul(76)/10_000).min(10_000_000)) as u32}
}
