#!/usr/bin/env python3
"""Minimal receiver for the TCP log records of dp-lslviz and synth-outlet.

Standard library only. Listens where Python's `logging.handlers.SocketHandler`
sends by default (localhost:9020) and prints every record:

    python3 tools/log_receiver.py                # in one terminal
    dp-lslviz --log-tcp --log-tcp-level debug monitor   # in another

Any receiver for SocketHandler works the same way (the logging cookbook's
example, or your own application's `logging` setup): the records arrive as
ordinary `logging.LogRecord`s, named after the Rust modules with dots
(`lslviz_app.monitor`), so `logging.getLogger("lslviz_app")` filters them.

Security: records are pickles, and unpickling data from the network can run
code. This script therefore only listens on localhost.
"""

import argparse
import logging
import logging.handlers
import pickle
import socketserver
import struct


class RecordHandler(socketserver.StreamRequestHandler):
    def handle(self):
        while True:
            header = self.rfile.read(4)
            if len(header) < 4:
                return  # sender closed the connection
            (length,) = struct.unpack(">L", header)
            record = logging.makeLogRecord(pickle.loads(self.rfile.read(length)))
            logging.getLogger(record.name).handle(record)


class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--port", type=int, default=logging.handlers.DEFAULT_TCP_LOGGING_PORT)
    parser.add_argument("--level", default="DEBUG", help="minimum level to print")
    args = parser.parse_args()
    logging.basicConfig(
        level=args.level.upper(),
        format="%(asctime)s %(levelname)-8s %(processName)s [%(threadName)s] %(name)s: %(message)s",
    )
    with Server(("localhost", args.port), RecordHandler) as server:
        print(f"listening on localhost:{args.port}, Ctrl+C to stop")
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass


if __name__ == "__main__":
    main()
