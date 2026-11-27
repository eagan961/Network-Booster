use anyhow::{bail,Result};
use booster_core::*;
use clap::{Parser,Subcommand};
use std::path::Path;

#[derive(Parser)]
#[command(about="Universal Linux Network Booster",version)]
struct Opt {#[arg(long,global=true)]json:bool,#[command(subcommand)]cmd:Cmd}
#[derive(Subcommand)]
enum Cmd{Status,Apps,Stats,History,Diagnostics,Enable,Disable,Mode{#[arg(value_parser=["automatic","manual","disabled"])]value:String},Priority{id:String,#[arg(value_parser=["automatic","high","normal","low"])]value:String},Reset{id:Option<String>,#[arg(long)]all:bool},Configure{#[arg(long)]interface:Option<String>,#[arg(long)]upload_kbit:Option<u32>,#[arg(long)]estimate:Option<bool>,#[arg(long)]cooldown:Option<u32>,#[arg(long)]persist:Option<bool>},ResetSettings}
fn run()->Result<()>{
 let opt=Opt::parse();if matches!(opt.cmd,Cmd::Diagnostics){
 let binaries=["tc","ss","ip","nft","systemctl"].map(|name|(name,["/usr/sbin","/usr/bin","/sbin","/bin"].iter().any(|dir|Path::new(dir).join(name).is_file())));
 let report=serde_json::json!({"tools":binaries,"cgroup_v2":Path::new("/sys/fs/cgroup/cgroup.controllers").exists(),"btf":Path::new("/sys/kernel/btf/vmlinux").exists(),"socket":booster_ipc::socket_path(),"daemon":booster_ipc::call(&Request::Status).map(|s|(s.shaping,s.warnings)).map_err(|e|e.to_string())});
 println!("{}",serde_json::to_string_pretty(&report)?);return Ok(())}
 let req=match &opt.cmd{
 Cmd::Enable=>Request::SetMode(Mode::Automatic),Cmd::Disable=>Request::SetMode(Mode::Disabled),Cmd::Mode{value}=>Request::SetMode(serde_json::from_value(value.clone().into())?),
 Cmd::Priority{id,value}=>Request::SetPriority{id:id.clone(),priority:if value=="automatic"{None}else{Some(serde_json::from_value(value.clone().into())?)}},
 Cmd::Reset{id:Some(id),all:false}=>Request::SetPriority{id:id.clone(),priority:None},Cmd::Reset{id:None,all:true}=>Request::ResetAll,Cmd::Reset{..}=>bail!("specify an application ID or --all"),
 Cmd::Configure{interface,upload_kbit,estimate,cooldown,persist}=>{let mut s=booster_ipc::call(&Request::Status)?.settings;if let Some(i)=interface{s.interface=(i!="auto").then(||i.clone())}if let Some(x)=upload_kbit{s.upload_kbit=*x}if let Some(x)=estimate{s.estimate=*x}if let Some(x)=cooldown{s.cooldown_secs=*x}if let Some(x)=persist{s.persist=*x} s.validate()?;Request::Configure(s)},
 Cmd::ResetSettings=>Request::ResetSettings,_=>Request::Status};
 let s=booster_ipc::call(&req)?;
 let v=match opt.cmd{Cmd::Apps=>serde_json::to_value(&s.apps)?,Cmd::History=>serde_json::to_value(&s.history)?,Cmd::Stats=>serde_json::json!({"interface":s.interface,"rx_bytes_sec":s.rx_bps,"tx_bytes_sec":s.tx_bps,"tcp_rtt_ms":s.rtt_ms,"congested":s.congested}),_=>serde_json::json!({"mode":s.mode,"settings":s.settings,"interface":s.interface,"backend":s.backend,"shaping":s.shaping,"warnings":s.warnings,"applications":s.apps.len()})};
 if !opt.json && matches!(opt.cmd,Cmd::Apps){println!("PRIORITY\tRX B/s\tTX B/s\tAPPLICATION ID");for a in s.apps {println!("{:?}\t{}\t{}\t{}",a.effective,a.rx_bps.map_or("?".into(),|x|x.to_string()),a.tx_bps.map_or("?".into(),|x|x.to_string()),a.id.escape_default());}}else{println!("{}",serde_json::to_string_pretty(&v)?);}Ok(())
}
fn main()->Result<()>{run()}
