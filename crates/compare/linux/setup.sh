#!/usr/bin/env bash
# Prepares a fresh Ubuntu 24.04 machine for runs.sh: Docker, the pinned
# Rust toolchain, the settings Elasticsearch needs, and a release build
# of the benchmark's client. Run from the repository's root, as a user
# with sudo.

set -euo pipefail
cd "$(dirname "$0")/../../.."

sudo apt-get update -q
sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -q \
  docker.io docker-compose-v2 docker-buildx build-essential perl python3 zlib1g-dev \
  pkg-config curl time util-linux
sudo usermod -aG docker "$USER"

# Elasticsearch's documented production setting for Docker hosts.
echo 'vm.max_map_count=262144' | sudo tee /etc/sysctl.d/99-elasticsearch.conf > /dev/null
sudo sysctl -q --system

if ! command -v cargo > /dev/null; then
  curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
fi
# shellcheck disable=SC1091
. "$HOME/.cargo/env"
cargo build --release -q -p compare

# The images, built and pulled now so that no run waits for them.
sudo docker compose build -q
(cd stack && sudo docker compose build -q sync && sudo docker compose pull -q --ignore-buildable)
