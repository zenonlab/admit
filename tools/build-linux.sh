#!/bin/sh
# forge runner of the Linux build (forge-linux.conf, `runner {linux}`): the cargo arguments are forge's, appended.
# WARNING the target lives in memory (/dev/shm), never on a Windows drive (slow through the bridge, and disk wear).
set -e
cd "$(dirname "$0")/.."
CARGO_TARGET_DIR=/dev/shm/admit-linux cargo "$@"
