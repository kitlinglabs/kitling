#!/bin/sh
for f in "$1"/*; do sips -Z 1024 "$f"; done
