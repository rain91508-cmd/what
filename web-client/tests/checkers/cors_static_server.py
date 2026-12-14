#!/usr/bin/env python3
"""Tiny static file server with permissive CORS, for checkers that
need a cross-origin file URL (check_blobwave's URL-import segment).
Usage: cors_static_server.py <port> <directory>"""
import http.server
import sys


class CORSHandler(http.server.SimpleHTTPRequestHandler):
    def end_headers(self):
        self.send_header("Access-Control-Allow-Origin", "*")
        super().end_headers()

    def log_message(self, *args):
        pass


if __name__ == "__main__":
    port = int(sys.argv[1])
    directory = sys.argv[2]
    handler = lambda *a, **kw: CORSHandler(*a, directory=directory, **kw)
    http.server.ThreadingHTTPServer(("127.0.0.1", port), handler).serve_forever()
