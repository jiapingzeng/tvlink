#!/bin/sh
# What building tvlink needs on Ubuntu or Debian.
set -eu
sudo apt-get update
sudo apt-get install -y --no-install-recommends build-essential cmake pkg-config \
    libfontconfig-dev libwayland-dev libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev
