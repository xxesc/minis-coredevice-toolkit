#!/usr/bin/env python3
"""CDTK RSD TCP relay: listens on the WireGuard address 10.7.0.1 and forwards each
connection to the phone's passthrough session, same port.

    cdtk-*  -->  10.7.0.1:<port> (this relay)  -->  TARGET_HOST:<port>  -->  iOS remoted

Upstream connections are made from UPSTREAM_HOST with the client's source port; this
is the form that was verified (see references/WIREGUARD_RELAY.md).

Ports: 49152 (the RPPairing listener) and 62078-65535 (the listener ports RSD hands
out at run time). Each port is one listening socket, so the service unit raises
LimitNOFILE.
"""
import asyncio
import contextlib

LISTEN_HOST = "10.7.0.1"
LISTEN_PORTS = [49152] + list(range(62078, 65536))
TARGET_HOST = "10.77.0.3"  # channel address: the passthrough session's self-ip in Surge
UPSTREAM_HOST = "10.77.0.1"


async def pump(reader, writer):
    try:
        while True:
            data = await reader.read(65536)
            if not data:
                break
            writer.write(data)
            await writer.drain()
    except (ConnectionError, asyncio.TimeoutError, OSError):
        pass
    finally:
        with contextlib.suppress(Exception):
            writer.close()


async def handle(client_reader, client_writer):
    client_port = client_writer.get_extra_info("peername")[1]
    listen_port = client_writer.get_extra_info("sockname")[1]
    target = (TARGET_HOST, listen_port)
    try:
        target_reader, target_writer = await asyncio.wait_for(
            asyncio.open_connection(*target, local_addr=(UPSTREAM_HOST, client_port)), timeout=12
        )
    except Exception as exc:
        print(f"upstream {listen_port} connect failed: {type(exc).__name__}", flush=True)
        client_writer.close()
        return
    await asyncio.gather(
        pump(client_reader, target_writer),
        pump(target_reader, client_writer),
        return_exceptions=True,
    )
    for writer in (client_writer, target_writer):
        with contextlib.suppress(Exception):
            await writer.wait_closed()


async def main():
    servers = [await asyncio.start_server(handle, LISTEN_HOST, port) for port in LISTEN_PORTS]
    print(f"CDTK RSD relay listening on {LISTEN_HOST}:49152 and 62078-65535", flush=True)
    async with asyncio.TaskGroup() as group:
        for server in servers:
            group.create_task(server.serve_forever())


asyncio.run(main())
