//! Shared wire schema, configuration constraints and evidence-based classification.
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, net::SocketAddr};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all="lowercase")]
pub enum Priority { High, #[default] Normal, Low }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all="lowercase")]
pub enum Mode { Automatic, Manual, #[default] Disabled }

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default,deny_unknown_fields)]
pub struct Settings { pub interface:Option<String>, pub upload_kbit:u32, pub estimate:bool, pub cooldown_secs:u32, pub persist:bool }
impl Default for Settings {
 fn default()->Self {Self{interface:None,upload_kbit:0,estimate:false,cooldown_secs:12,persist:true}}
}
impl Settings {
 pub fn validate(&self)->Result<()> {
 ensure!(self.upload_kbit==0 || (64..=10_000_000).contains(&self.upload_kbit),"upload bandwidth must be zero or 64–10000000 kbit/s");
 ensure!((2..=300).contains(&self.cooldown_secs),"cooldown must be 2–300 seconds");
 if let Some(i)=&self.interface { ensure!(!i.is_empty() && i.len()<16 && !i.starts_with(['-','.']) && i.bytes().all(|c|c.is_ascii_alphanumeric() || b"-_.".contains(&c)), "invalid interface name"); }
 Ok(())
 }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default,deny_unknown_fields)]
pub struct Config {pub mode:Mode,pub settings:Settings,pub preferences:BTreeMap<String,Priority>}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Request { Status,SetMode(Mode),SetPriority{id:String,priority:Option<Priority>},ResetAll,Configure(Settings),ResetSettings }

#[derive(Clone, Debug, Default)]
pub struct Sample {pub interface:Option<String>, pub rx_bps:u64,pub tx_bps:u64,pub rtt_ms:Option<f64>,pub warnings:Vec<String>,pub apps:Vec<Observation>}
#[derive(Clone, Debug, Default)]
pub struct Observation {pub id:String,pub name:String,pub pids:Vec<u32>,pub rx_bps:Option<u64>,pub tx_bps:Option<u64>,pub packets_ps:Option<f64>,pub flows:Vec<Flow>}
#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct Flow {pub cookie:u64,pub src:SocketAddr,pub dst:SocketAddr,pub udp:bool}
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Rule {pub cookie:u64,pub src:SocketAddr,pub dst:SocketAddr,pub udp:bool,pub priority:Priority}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct App {pub id:String,pub name:String,pub pids:Vec<u32>,pub rx_bps:Option<u64>,pub tx_bps:Option<u64>,pub auto:Priority,pub effective:Priority,pub manual:Option<Priority>,pub connections:usize,pub reason:String,pub rx_bytes:u64,pub tx_bytes:u64}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Point {pub unix:u64,pub rx_bps:u64,pub tx_bps:u64,pub rtt_ms:Option<f64>}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Backend {
    #[default]
    Unverified,
    DesktopMonitor,
    SystemMonitor,
    Optimizing,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Snapshot {pub mode:Mode,pub settings:Settings,pub interface:Option<String>,pub rx_bps:u64,pub tx_bps:u64,pub rtt_ms:Option<f64>,pub congested:bool,#[serde(default)] pub backend:Backend,pub shaping:String,pub warnings:Vec<String>,pub apps:Vec<App>,pub history:Vec<Point>}

fn evidence(app:&Observation)->(Priority,&'static str){
 let name=app.name.to_ascii_lowercase();
 let rx=app.rx_bps.unwrap_or_default(); let tx=app.tx_bps.unwrap_or_default();
 let pps=app.packets_ps.unwrap_or_default();
 let total=rx.saturating_add(tx);
 let interactive=["mumble","remmina","moonlight","parsec","freerdp","teamspeak"].iter().any(|s|name.contains(s));
 let bulk=["rsync","rclone","syncthing","steam","wget","aria2","torrent","packagekit","pacman","apt","dnf","zypper"].iter().any(|s|name.contains(s));
 if !app.flows.is_empty() && interactive && (total>0 || app.flows.iter().any(|f|f.udp)) {return (Priority::High,"interactive application with a connected socket")}
 if bulk && total>=128*1024 {return (Priority::Low,"bulk-transfer application with sustained traffic")}
 if total>=2*1024*1024 && rx.max(tx)/rx.min(tx).max(1)>=12 && pps>0. && total as f64/pps>850. {return (Priority::Low,"large asymmetric transfer with full-sized segments")}
 if (12.0..=240.).contains(&pps) && rx>256 && tx>256 && total as f64/pps<450. && app.flows.len()<=6 {return (Priority::High,"frequent small bidirectional segments on few flows")}
 (Priority::Normal,"insufficient evidence for a specialized priority")
}
#[derive(Default)]
pub struct Classifier { current:Priority,candidate:Priority,since:u64,last_change:u64,observations:u32 }
impl Classifier {
 pub fn update(&mut self,app:&Observation,now:u64,cooldown:u32)->(Priority,String){
 let (next,why)=evidence(app);
 if next!=self.candidate {self.candidate=next;self.since=now;self.observations=0;}
 self.observations=self.observations.saturating_add(1);
 if self.observations>=3 && now.saturating_sub(self.since)>=4 && now.saturating_sub(self.last_change)>=cooldown.into(){if self.current!=next {self.last_change=now;} self.current=next;}
 (self.current,if next!=self.current{format!("awaiting consistent evidence: {why}")}else{why.into()})
 }
}
pub fn effective(mode:Mode,manual:Option<Priority>,auto:Priority)->Priority{
 match mode{ Mode::Disabled=>Priority::Normal,Mode::Manual=>manual.unwrap_or_default(),Mode::Automatic=>manual.unwrap_or(auto)}
}
#[cfg(test)]
mod tests{
use super::*;
#[test] fn unknown_interactive_then_bulk(){let mut c=Classifier::default();let mut app=Observation{rx_bps:Some(3000),tx_bps:Some(3000),packets_ps:Some(100.),flows:vec![Flow{cookie:0,src:"127.0.0.1:1".parse().unwrap(),dst:"127.0.0.1:2".parse().unwrap(),udp:false}],..Default::default()};for t in [12,14]{assert_eq!(c.update(&app,t,12).0,Priority::Normal)}assert_eq!(c.update(&app,16,12).0,Priority::High);app.rx_bps=Some(4000000);app.packets_ps=Some(2700.);for t in [18,20,22]{assert_eq!(c.update(&app,t,12).0,Priority::High)}assert_eq!(c.update(&app,28,12).0,Priority::Low);}
#[test] fn modes(){assert_eq!(effective(Mode::Automatic,Some(Priority::Low),Priority::High),Priority::Low);assert_eq!(effective(Mode::Manual,None,Priority::High),Priority::Normal);assert_eq!(effective(Mode::Disabled,Some(Priority::High),Priority::High),Priority::Normal);}
#[test] fn validate_config(){for name in ["../lo","-o","", "a b","x/y"]{assert!(Settings{interface:Some(name.into()),..Default::default()}.validate().is_err());}}
}
