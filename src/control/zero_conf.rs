/*
Chronokeep Portal - RFID Tag Reading Software
Copyright (C) 2026 James Sentinella

This program is free software: you can redistribute it and/or modify
it under the terms of the GNU Affero General Public License as published by
the Free Software Foundation, either version 3 of the License, or
(at your option) any later version.

This program is distributed in the hope that it will be useful,
but WITHOUT ANY WARRANTY; without even the implied warranty of
MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
GNU Affero General Public License for more details.

You should have received a copy of the GNU Affero General Public License
along with this program.  If not, see <https://www.gnu.org/licenses/>.
 */

use std::{collections::HashSet, net::{UdpSocket, Ipv4Addr, SocketAddr}, sync::{Arc, Mutex}, time::{Duration, Instant}, io::ErrorKind, str::FromStr};

use rand::RngExt;
use socket2::{Socket, Domain, Type, Protocol};

use crate::database::{Database, sqlite};

use super::SETTING_PORTAL_NAME;

pub const ZERO_CONF_REQUEST: &str = "[DISCOVER_CHRONO_SERVER_REQUEST]";
pub const ZERO_CONF_MULTICAST_ADDR: &str = "224.0.44.88";
pub const ZERO_CONF_PORT: u16 = 4488;
/// How often to look for network interfaces that have come up since the last look.
const INTERFACE_CHECK_INTERVAL: Duration = Duration::from_secs(30);

/// An address and the number the system gave the interface that has it. An adapter that is
/// unplugged and plugged back in gets a new number, and has to join the multicast group again
/// even if it gets the same address. Before, only the address was looked at, so one back within
/// INTERFACE_CHECK_INTERVAL never joined again, and portal couldn't be found through it.
type InterfaceAddress = (Option<u32>, Ipv4Addr);

/// The addresses in `current` that haven't joined the multicast group yet.
pub(crate) fn new_interfaces(joined: &HashSet<InterfaceAddress>, current: &[InterfaceAddress]) -> Vec<InterfaceAddress> {
    let mut seen = HashSet::new();
    current.iter().copied()
        .filter(|a| !a.1.is_loopback() && !joined.contains(a) && seen.insert(*a))
        .collect()
}

/// The answer to a discovery request: "[name|id|port]". The desktop app reads the
/// name as everything up to the first "|", so one in the portal's name is sent as
/// "/". Before, a name like "Finish | Main" gave a reply the app couldn't read, and
/// it couldn't connect to the portal at all.
pub(crate) fn discovery_reply(name: &str, server_id: &str, port: u16) -> String {
    format!("[{}|{}|{}]", name.replace('|', "/"), server_id, port)
}

/// Whether joining failed because that interface has already joined. Windows calls that an
/// invalid argument.
fn already_joined(e: &std::io::Error) -> bool {
    e.kind() == ErrorKind::AddrInUse || (cfg!(windows) && e.kind() == ErrorKind::InvalidInput)
}

/// This computer's IPv4 addresses.
fn interface_addresses() -> Vec<InterfaceAddress> {
    match if_addrs::get_if_addrs() {
        Ok(addrs) => addrs.into_iter().filter_map(|iface| match iface.addr {
            if_addrs::IfAddr::V4(addr) => Some((iface.index, addr.ip)),
            _ => None,
        }).collect(),
        Err(e) => {
            println!("Error getting network interfaces: {e}");
            Vec::new()
        }
    }
}

pub struct ZeroConf {
    sqlite: Arc<Mutex<sqlite::SQLite>>,
    server_id: String,
    control_port: u16,
    keepalive: Arc<Mutex<bool>>,
    socket: UdpSocket,
    /// Addresses that have joined the multicast group.
    joined: Mutex<HashSet<InterfaceAddress>>,
}

impl ZeroConf {
    pub fn new(sqlite: Arc<Mutex<sqlite::SQLite>>, control_port: &u16, keepalive: Arc<Mutex<bool>>) -> Result<ZeroConf, &'static str> {
        let chars: Vec<char> = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789".chars().collect();
        let mut server_id = String::from("");
        let mut rng = rand::rng();
        for _ in 0..10 {
            server_id.push(chars[rng.random_range(0..chars.len())])
        }
        println!("Zero Conf Server id is {}, port is {}", server_id, ZERO_CONF_PORT);
        let socket = match Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)) {
            Ok(sock) => sock,
            Err(e) => {
                println!("Something went wrong trying to create our socket: {e}");
                return Err("unable to create udp socket")
            }
        };
        let address: SocketAddr = match format!("0.0.0.0:{ZERO_CONF_PORT}").parse() {
            Ok(a) => a,
            Err(e) => {
                println!("Error creating SockAddr: {e}");
                return Err("unable to create sock address")
            }
        };
        let address = address.into();
        // on windows specifically, SO_REUSEADDR must be set before bind or
        // it does not work
        match socket.set_reuse_address(true) {
            Ok(_) => {}
            Err(e) => {
                println!("Unable to set SO_REUSEADDR to true: {e}");
                return Err("error setting SO_REUSEADDR to true")
            }
        }
        match socket.bind(&address) {
            Ok(_) => {
                println!("Zero conf socket successfully bound.");
            }
            Err(e) => {
                println!("Error binding zero conf socket: {e}");
                return Err("error binding socket")
            }
        }
        let socket: UdpSocket = socket.into();
        match socket.set_read_timeout(Some(Duration::new(2,0))) {
            Ok(_) => {},
            Err(e) => {
                println!("Unable to set read timeout on socket: {e}");
                return Err("unable to set read timeout")
            }
        }
        let control_port = *control_port;
        let zero_conf = ZeroConf {
            sqlite,
            server_id,
            control_port,
            keepalive,
            socket,
            joined: Mutex::new(HashSet::new()),
        };
        zero_conf.join_new_interfaces();
        Ok(zero_conf)
    }

    /// Joins the multicast group on every interface that hasn't yet. Run at startup
    /// and every INTERFACE_CHECK_INTERVAL: portal usually starts before the network is
    /// up, and before, an interface that came up later was never joined, so portal
    /// couldn't be found until it restarted. One interface failing no longer turns
    /// discovery off on the others either. An address that has gone is forgotten, so an
    /// interface unplugged and plugged back in joins again.
    fn join_new_interfaces(&self) {
        let Ok(multicast) = Ipv4Addr::from_str(ZERO_CONF_MULTICAST_ADDR) else { return };
        let Ok(mut joined) = self.joined.lock() else { return };
        let current = interface_addresses();
        joined.retain(|a| current.contains(a));
        for (index, ip) in new_interfaces(&joined, &current) {
            match self.socket.join_multicast_v4(&multicast, &ip) {
                Ok(_) => {
                    println!("Successfully joined multicast group on ip {ip}.");
                    joined.insert((index, ip));
                },
                // Its interface already joined, under another address.
                Err(e) if already_joined(&e) => {
                    joined.insert((index, ip));
                },
                Err(e) => println!("Unable to join multicast group on ip {ip}. {e}"),
            }
        }
    }
    
    pub fn run_loop(&self) {
        let mut buffer = [0; 4096];
        let mut last_interface_check = Instant::now();
        loop {
            if last_interface_check.elapsed() >= INTERFACE_CHECK_INTERVAL {
                self.join_new_interfaces();
                last_interface_check = Instant::now();
            }
            if let Ok(ka) = self.keepalive.lock() {
                if *ka == false {
                    break;
                }
            } else {
                break;
            }
            let (amt, src) = match self.socket.recv_from(&mut buffer) {
                Ok(a) => {
                    a
                },
                Err(e) => {
                    match e.kind() {
                        ErrorKind::TimedOut |
                        ErrorKind::WouldBlock => {},
                        _ => {
                            println!("Zero Conf - Error receiving: {e}");
                        }
                    }
                    continue
                }
            };
            match std::str::from_utf8(&buffer[0..amt]) {
                Ok(rcvd) => { 
                    match rcvd {
                        ZERO_CONF_REQUEST => {
                            let mut response = discovery_reply("Unknown", &self.server_id, self.control_port);
                            if let Ok(sq) = self.sqlite.lock() {
                                match sq.get_setting(SETTING_PORTAL_NAME) {
                                    Ok(name) => {
                                        response = discovery_reply(name.value(), &self.server_id, self.control_port)
                                    }
                                    Err(e) => {
                                        println!("Error getting server name: {e}")
                                    }
                                }
                            }
                            match self.socket.send_to(response.as_bytes(), src) {
                                Ok(num) => {
                                    println!("Sent {response} -- {src} -- {num} bytes.");
                                },
                                Err(e) => {
                                    println!("Error sending response: {e}");
                                }
                            };
                        },
                        u => {
                            println!("Unknown request received: {u}");
                        }
                    };
                },
                Err(e) => {
                    println!("Error translating value received: {e}");
                }
            };
        }
        // Leave the multicast group on every interface that joined it.
        if let Ok(multicast) = Ipv4Addr::from_str(ZERO_CONF_MULTICAST_ADDR) {
            let joined: Vec<Ipv4Addr> = self.joined.lock().map(|j| j.iter().map(|(_, ip)| *ip).collect()).unwrap_or_default();
            for ip in joined {
                match self.socket.leave_multicast_v4(&multicast, &ip) {
                    Ok(_) => println!("Successfully left multicast group on ip {ip}."),
                    Err(e) => println!("Unable to leave multicast group. {e}"),
                }
            }
        }
        println!("Zero Conf Server has shut down.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bar_in_the_portal_name_doesnt_break_the_discovery_reply() {
        assert_eq!(discovery_reply("Finish", "AbC123xyZ0", 4488), "[Finish|AbC123xyZ0|4488]");
        assert_eq!(discovery_reply("Finish | Main", "AbC123xyZ0", 4488), "[Finish / Main|AbC123xyZ0|4488]");
    }

    #[test]
    fn joining_twice_on_one_interface_counts_as_joined() {
        // What an interface that changed its address gets.
        let socket = UdpSocket::bind("0.0.0.0:0").unwrap();
        let group = Ipv4Addr::from_str(ZERO_CONF_MULTICAST_ADDR).unwrap();
        socket.join_multicast_v4(&group, &Ipv4Addr::LOCALHOST).unwrap();
        let again = socket.join_multicast_v4(&group, &Ipv4Addr::LOCALHOST).unwrap_err();
        assert!(already_joined(&again), "{again:?}");
    }

    #[test]
    fn only_interfaces_not_yet_joined_are_joined() {
        let loopback = (Some(1), Ipv4Addr::LOCALHOST);
        let lan = (Some(2), Ipv4Addr::new(192, 168, 1, 20));
        let wifi = (Some(3), Ipv4Addr::new(10, 0, 0, 5));
        let mut joined = HashSet::new();
        // At boot only the LAN is up.
        assert_eq!(new_interfaces(&joined, &[loopback, lan]), [lan]);
        joined.insert(lan);
        // Wi-Fi comes up later.
        assert_eq!(new_interfaces(&joined, &[loopback, lan, wifi, wifi]), [wifi]);
        joined.insert(wifi);
        assert!(new_interfaces(&joined, &[lan, wifi]).is_empty());
        // The Wi-Fi adapter is unplugged and plugged back in, and gets the same address.
        let replugged = (Some(4), wifi.1);
        assert_eq!(new_interfaces(&joined, &[lan, replugged]), [replugged]);
    }
}
