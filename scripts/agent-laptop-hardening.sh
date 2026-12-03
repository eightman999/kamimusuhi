#!/bin/bash
# agent-laptop (Debian 13) の最低限ハードニング: unattended-upgrades + zram
# 対話実行用（sudo パスワード入力が必要）。可逆: 設定はコメント付きで明示。
set -euo pipefail

echo "==> unattended-upgrades を導入"
sudo apt-get update -qq
sudo apt-get install -y unattended-upgrades

# Debian 既定の 20auto-upgrades は対話的 dpkg-reconfigure で書かれるため、
# 非対話で同内容を明示書き込み（毎日: パッケージリスト更新 + 自動適用）。
echo "==> 自動更新を毎日有効化 (/etc/apt/apt.conf.d/20auto-upgrades)"
printf 'APT::Periodic::Update-Package-Lists "1";\nAPT::Periodic::Unattended-Upgrade "1";\n' \
  | sudo tee /etc/apt/apt.conf.d/20auto-upgrades >/dev/null

echo "==> zram (zram-tools) を導入"
sudo apt-get install -y zram-tools

# zram 設定: zstd、RAM の 50%（11GB の約半分）、disk swap より優先（PRIORITY=100）
echo "==> zram 設定 (/etc/default/zramswap)"
printf 'ALGO=zstd\nPERCENT=50\nPRIORITY=100\n' | sudo tee /etc/default/zramswap >/dev/null
sudo systemctl enable --now zramswap.service

echo "==> disk swap (/dev/sda5) を当面オフにして zram へ一本化"
# fstab は変更しない（再起動後も残るが、優先度は zram が上）。今セッションで外すだけ。
sudo swapoff /dev/sda5 || true

echo "==> 検証"
free -h | grep -E 'Mem|Swap'
systemctl is-enabled unattended-upgrades zramswap
cat /proc/swaps
