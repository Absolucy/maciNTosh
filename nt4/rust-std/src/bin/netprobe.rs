use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::process::ExitCode;
use std::time::Duration;

const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;
const WAIT: Option<Duration> = Some(Duration::from_secs(5));

fn tcp() -> io::Result<()> {
    let listener = TcpListener::bind((LOCAL, 0))?;
    let mut client = TcpStream::connect(listener.local_addr()?)?;
    let (mut server, peer) = listener.accept()?;
    if peer != client.local_addr()? {
        return Err(io::Error::other("unexpected TCP peer"));
    }
    server.set_read_timeout(WAIT)?;
    client.set_read_timeout(WAIT)?;
    client.write_all(b"ping")?;
    let mut data = [0; 4];
    server.read_exact(&mut data)?;
    server.write_all(&data)?;
    data.fill(0);
    client.read_exact(&mut data)?;
    if &data != b"ping" {
        return Err(io::Error::other("bad TCP echo"));
    }
    Ok(())
}

fn udp() -> io::Result<()> {
    let receiver = UdpSocket::bind((LOCAL, 0))?;
    let sender = UdpSocket::bind((LOCAL, 0))?;
    receiver.set_read_timeout(WAIT)?;
    sender.send_to(b"ping", receiver.local_addr()?)?;
    let mut data = [0; 16];
    let (n, peer) = receiver.recv_from(&mut data)?;
    if peer != sender.local_addr()? || &data[..n] != b"ping" {
        return Err(io::Error::other("bad UDP datagram"));
    }
    Ok(())
}

fn resolve() -> io::Result<()> {
    if !("localhost", 1234)
        .to_socket_addrs()?
        .any(|a| a.ip() == LOCAL && a.port() == 1234)
    {
        return Err(io::Error::other("localhost missing"));
    }
    Ok(())
}

fn main() -> ExitCode {
    println!("NT4 Rust std::net");
    let mut status = ExitCode::SUCCESS;
    for (name, test) in [
        ("TCP", tcp as fn() -> _),
        ("UDP", udp),
        ("localhost", resolve),
    ] {
        match test() {
            Ok(()) => println!("{name} OK"),
            Err(e) => {
                println!("{name} failed: {e}");
                status = ExitCode::FAILURE;
            }
        }
    }
    status
}
