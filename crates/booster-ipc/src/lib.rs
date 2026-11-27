//! Length-prefixed local RPC. The system socket is created inside a protected runtime directory.
use anyhow::{ensure, Context, Result};
use booster_core::{Request, Snapshot};
use std::{env,io::{Read,Write},os::unix::net::UnixStream,path::{Path,PathBuf},time::Duration};

pub const SYSTEM_SOCKET:&str="/run/network-booster/control.sock";
pub type Reply=std::result::Result<Snapshot,String>;
pub fn socket_path()->PathBuf{env::var_os("BOOSTER_SOCKET").map(PathBuf::from).unwrap_or_else(||SYSTEM_SOCKET.into())}
fn receive(s:&mut UnixStream,max:usize)->Result<Vec<u8>>{
 let mut len=[0;4];s.read_exact(&mut len)?;let len=u32::from_be_bytes(len) as usize;
 ensure!(len<=max,"IPC frame exceeds limit");let mut buf=vec![0;len];s.read_exact(&mut buf)?;Ok(buf)
}
fn send(s:&mut UnixStream,bytes:&[u8],max:usize)->Result<()>{
 ensure!(bytes.len()<=max,"IPC frame exceeds limit");s.write_all(&(bytes.len() as u32).to_be_bytes())?;s.write_all(bytes)?;Ok(())
}
pub fn deadlines(s:&UnixStream)->Result<()>{s.set_read_timeout(Some(Duration::from_secs(5)))?;s.set_write_timeout(Some(Duration::from_secs(5)))?;Ok(())}
pub fn read_request(s:&mut UnixStream)->Result<Request>{Ok(serde_json::from_slice(&receive(s,8192)?)?)}
pub fn reply(s:&mut UnixStream,r:&Reply)->Result<()>{send(s,&serde_json::to_vec(r)?,16<<20)}
pub fn call(req:&Request)->Result<Snapshot>{
 call_at(&socket_path(), req)
}
pub fn call_at(path: &Path, req: &Request) -> Result<Snapshot> {
 let mut s=UnixStream::connect(path).with_context(||format!("connect to {} (check service and operator group)",path.display()))?;
 deadlines(&s)?;
 if path==Path::new(SYSTEM_SOCKET){
 // SAFETY: Linux SO_PEERCRED initializes a ucred and writes its returned length.
 let mut cred=std::mem::MaybeUninit::<libc::ucred>::uninit();let mut len=std::mem::size_of::<libc::ucred>() as libc::socklen_t;
 use std::os::fd::AsRawFd;
 let rc=unsafe{libc::getsockopt(s.as_raw_fd(),libc::SOL_SOCKET,libc::SO_PEERCRED,cred.as_mut_ptr().cast(),&mut len)};
 ensure!(rc==0 && len as usize==std::mem::size_of::<libc::ucred>() && unsafe{cred.assume_init()}.uid==0,"invalid system daemon credentials");
 }
 send(&mut s,&serde_json::to_vec(req)?,8192)?;
 serde_json::from_slice::<Reply>(&receive(&mut s,16<<20)?)?.map_err(anyhow::Error::msg)
}
#[cfg(test)]mod tests{use super::*;#[test]fn oversized_request(){let(mut a,mut b)=UnixStream::pair().unwrap();a.write_all(&999999u32.to_be_bytes()).unwrap();assert!(read_request(&mut b).is_err())}}
