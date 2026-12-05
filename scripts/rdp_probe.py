#!/usr/bin/env python3
"""Sonde RDP minimale pour les tests d'Osmose (bibliothèque standard uniquement).

  rdp_probe.py x224 HOTE PORT [--timeout S] [--protocols N]
      Envoie une requête de connexion X.224 (MS-RDPBCGR 2.2.1.1) et affiche la réponse :
        selected=<protocole>   le serveur a accepté (1 = TLS)
        failure=<code>         le serveur a refusé (1 = SSL_REQUIRED_BY_SERVER, …)
        no-response            aucune réponse (filtré)
      Code de sortie : 0 si le serveur a répondu (accepté ou refusé), 1 sinon.

  rdp_probe.py tls HOTE PORT [--min 1.2|1.3] [--max 1.2|1.3] [--timeout S]
      Négocie la sécurité TLS (PROTOCOL_SSL) puis la poignée de main TLS avec les
      versions indiquées. Affiche version, suite, type de clé et empreinte SHA-256
      (hexadécimal sans séparateur) du certificat.
      Code de sortie : 0 si la poignée de main a réussi, 1 sinon.
"""

from __future__ import annotations

import argparse
import hashlib
import socket
import ssl
import struct
import subprocess
import sys

PROTOCOL_RDP = 0
PROTOCOL_SSL = 1
PROTOCOL_HYBRID = 2

VERSIONS = {"1.2": ssl.TLSVersion.TLSv1_2, "1.3": ssl.TLSVersion.TLSv1_3}


def connection_request(protocols: int) -> bytes:
    """TPKT + X.224 Connection Request + RDP_NEG_REQ."""
    neg_req = struct.pack("<BBHI", 0x01, 0x00, 8, protocols)
    x224 = bytes([6 + len(neg_req), 0xE0, 0, 0, 0, 0, 0]) + neg_req
    return struct.pack(">BBH", 3, 0, 4 + len(x224)) + x224


def parse_confirm(data: bytes) -> tuple[str, int]:
    """Analyse une Connection Confirm. Renvoie ("selected"|"failure"|"plain", valeur)."""
    if len(data) < 11 or data[0] != 3:
        raise ValueError("réponse TPKT invalide")
    length = struct.unpack(">H", data[2:4])[0]
    if length > len(data):
        raise ValueError("réponse tronquée")
    if data[5] != 0xD0:
        raise ValueError(f"TPDU inattendu 0x{data[5]:02x}")
    neg = data[11:length]
    if len(neg) < 8:
        # Serveur sans négociation : sécurité RDP historique.
        return "plain", PROTOCOL_RDP
    kind, _flags, _size, value = struct.unpack("<BBHI", neg[:8])
    if kind == 0x02:
        return "selected", value
    if kind == 0x03:
        return "failure", value
    raise ValueError(f"type de négociation inconnu {kind}")


def recv_tpkt(sock: socket.socket) -> bytes:
    header = b""
    while len(header) < 4:
        chunk = sock.recv(4 - len(header))
        if not chunk:
            raise ConnectionError("connexion fermée")
        header += chunk
    length = struct.unpack(">H", header[2:4])[0]
    body = b""
    while len(body) < length - 4:
        chunk = sock.recv(length - 4 - len(body))
        if not chunk:
            raise ConnectionError("connexion fermée")
        body += chunk
    return header + body


def negotiate(host: str, port: int, protocols: int, timeout: float) -> tuple[socket.socket, str, int]:
    sock = socket.create_connection((host, port), timeout=timeout)
    sock.settimeout(timeout)
    sock.sendall(connection_request(protocols))
    kind, value = parse_confirm(recv_tpkt(sock))
    return sock, kind, value


def cmd_x224(args: argparse.Namespace) -> int:
    try:
        sock, kind, value = negotiate(args.host, args.port, args.protocols, args.timeout)
    except (OSError, ConnectionError, ValueError) as exc:
        print(f"no-response ({exc})")
        return 1
    sock.close()
    print(f"{kind}={value}")
    return 0


def cert_key_type(der: bytes) -> str:
    pem = ssl.DER_cert_to_PEM_cert(der)
    try:
        out = subprocess.run(
            ["openssl", "x509", "-noout", "-text"], input=pem, capture_output=True, text=True, check=True
        ).stdout
    except (OSError, subprocess.CalledProcessError):
        return "unknown"
    if "id-ecPublicKey" in out:
        curve = "prime256v1" if ("prime256v1" in out or "P-256" in out) else "other-curve"
        return f"ecdsa-{curve}"
    if "rsaEncryption" in out:
        return "rsa"
    return "unknown"


def cmd_tls(args: argparse.Namespace) -> int:
    try:
        sock, kind, value = negotiate(args.host, args.port, PROTOCOL_SSL, args.timeout)
    except (OSError, ConnectionError, ValueError) as exc:
        print(f"negotiation-failed ({exc})")
        return 1
    if kind != "selected" or value != PROTOCOL_SSL:
        print(f"tls-not-selected ({kind}={value})")
        sock.close()
        return 1
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE
    ctx.minimum_version = VERSIONS[args.min]
    ctx.maximum_version = VERSIONS[args.max]
    try:
        with ctx.wrap_socket(sock, server_hostname=None) as tls:
            der = tls.getpeercert(binary_form=True) or b""
            cipher = tls.cipher()
            fingerprint = hashlib.sha256(der).hexdigest()
            print(
                f"version={tls.version()} cipher={cipher[0] if cipher else '?'} "
                f"key={cert_key_type(der)} sha256={fingerprint}"
            )
    except (ssl.SSLError, OSError) as exc:
        print(f"handshake-failed ({exc.__class__.__name__}: {exc})")
        return 1
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("x224")
    p.add_argument("host")
    p.add_argument("port", type=int)
    p.add_argument("--timeout", type=float, default=10.0)
    p.add_argument("--protocols", type=int, default=PROTOCOL_SSL)
    p.set_defaults(func=cmd_x224)
    p = sub.add_parser("tls")
    p.add_argument("host")
    p.add_argument("port", type=int)
    p.add_argument("--min", choices=sorted(VERSIONS), default="1.2")
    p.add_argument("--max", choices=sorted(VERSIONS), default="1.3")
    p.add_argument("--timeout", type=float, default=15.0)
    p.set_defaults(func=cmd_tls)
    args = parser.parse_args()
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
