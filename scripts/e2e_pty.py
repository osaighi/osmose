#!/usr/bin/env python3
"""Exécute une commande (en pratique « ssh -tt … ») et répond à ses questions interactives.

Usage : e2e_pty.py [--timeout S] [--expect REGEX --answer TEXTE]... -- commande [arguments…]

Utilisé par scripts/test-e2e.sh pour les commandes de l'invité qui demandent une
confirmation dans un terminal (« osm wine install » : « Confirmer ? [o/N] »). Avec
« ssh -tt », le programme distant a un vrai terminal (pty côté invité) ; ce script lit sa
sortie et, dès que l'expression REGEX apparaît, envoie TEXTE suivi d'un saut de ligne
(une seule fois par paire, dans l'ordre). L'entrée reste ouverte jusqu'à la fin de la
commande (une fin de fichier prématurée vaudrait « non »).

Sortie : celle de la commande (retours chariot retirés), recopiée au fil de l'eau.
Code de sortie : celui de la commande ; 124 si le délai est dépassé (commande tuée) ;
125 si une question attendue n'est jamais apparue (la commande a été menée à terme).
Aucune donnée n'est interprétée par un shell : la commande est exécutée telle quelle.
"""

import argparse
import os
import re
import select
import signal
import subprocess
import sys
import time


def main() -> int:
    ap = argparse.ArgumentParser(add_help=True)
    ap.add_argument("--timeout", type=float, default=600.0)
    ap.add_argument("--expect", action="append", default=[])
    ap.add_argument("--answer", action="append", default=[])
    ap.add_argument("cmd", nargs=argparse.REMAINDER)
    args = ap.parse_args()
    cmd = args.cmd[1:] if args.cmd and args.cmd[0] == "--" else args.cmd
    if not cmd or len(args.expect) != len(args.answer):
        ap.error("commande manquante, ou --expect/--answer non appariés")
    pending = [(re.compile(e), a) for e, a in zip(args.expect, args.answer)]

    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, bufsize=0)
    assert proc.stdin is not None and proc.stdout is not None
    fd = proc.stdout.fileno()
    deadline = time.monotonic() + args.timeout
    seen = ""  # sortie depuis la dernière réponse (recherche de la question suivante)
    out = sys.stdout.buffer
    timed_out = False
    while True:
        left = deadline - time.monotonic()
        if left <= 0:
            timed_out = True
            break
        ready, _, _ = select.select([fd], [], [], min(left, 1.0))
        if not ready:
            if proc.poll() is not None:
                break
            continue
        chunk = os.read(fd, 65536)
        if not chunk:
            break
        chunk = chunk.replace(b"\r", b"")
        out.write(chunk)
        out.flush()
        seen += chunk.decode("utf-8", "replace")
        if pending and pending[0][0].search(seen):
            _, answer = pending.pop(0)
            seen = ""
            try:
                proc.stdin.write(answer.encode() + b"\n")
                proc.stdin.flush()
            except BrokenPipeError:
                pass
    if timed_out:
        proc.send_signal(signal.SIGTERM)
        try:
            proc.wait(10)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
        print("\n[e2e_pty] délai dépassé ({:.0f} s)".format(args.timeout), file=sys.stderr)
        return 124
    try:
        proc.stdin.close()
    except BrokenPipeError:
        pass
    rc = proc.wait()
    if pending:
        print("\n[e2e_pty] question jamais posée : {}".format(pending[0][0].pattern), file=sys.stderr)
        return 125 if rc == 0 else rc
    return rc


if __name__ == "__main__":
    sys.exit(main())
