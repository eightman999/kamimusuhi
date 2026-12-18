#!/bin/bash
# Humanoit MIT modules, Three.js, CC0-derived geometry and Mio's own rig.
# No third-party install hooks, Companion or proprietary asset pack.
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
src="$root/scripts/mio_humanoit"
assets="$root/deploy/resident/dashboard/assets/mio"
cache="$root/.local/mio/mio-build"
work=$(mktemp -d -t mio-3d.XXXXXXXX)
trap 'rm -rf "$work"' EXIT
mkdir -p "$cache" "$work/humanoit" "$work/node_modules/three"
archive() {
    local url=$1 name=$2 digest=$3 dir=$4
    if [[ ! -f "$cache/$name" ]]; then
        curl -q --proto '=https' --proto-redir '=https' -fsSL --retry 2 "$url" -o "$work/download"
        echo "$digest  $work/download" | shasum -a256 -c -
        mv "$work/download" "$cache/$name"
    fi
    echo "$digest  $cache/$name" | shasum -a256 -c -
    tar -xzf "$cache/$name" -C "$dir" --strip-components=1
}
archive https://codeload.github.com/azakhary/humanoit/tar.gz/577032eaa47d7a0e7d3e17f314a07f1b88553ba8 \
    humanoit.tar.gz 019e04599b37cd1fe087db70362faf20b91176c1fe5dc0f9db1733a28997a4a3 "$work/humanoit"
archive https://registry.npmjs.org/three/-/three-0.181.2.tgz \
    three-0.181.2.tgz 492c32ad1815b8ff261d398e0641e97df1f85fbc78cbc0a2d77bcf45de6e5cb0 "$work/node_modules/three"
# CC0 topology in editable, versioned form. Keep the private user mesh
# outside the checkout's tracked files.
cp "$src"/geometry/{digits,collar,corners}.json "$work/"
if [[ -f "$cache/statue/rig-490000.glb" || -f "$assets/sculpt.gz" ]]; then
    "$root/scripts/mio-avatar" --avatar-runtime
fi
cp "$src/"*.js "$work/"
cd "$work"
bun build stage.js --minify --target browser --format iife --outfile stage.bundle.js
{
    printf '/*!\nHumanoit · 577032e · https://github.com/azakhary/humanoit\n'
    cat humanoit/LICENSE
    printf '\nThree.js 0.181.2 · https://github.com/mrdoob/three.js\n'
    cat node_modules/three/LICENSE
    printf '\nShoulder and hand topology adapted from Blender Studio Human Base Meshes 1.4.1 (CC0)\n'
    printf '\n*/\n'
    sed 's/[[:blank:]]*$//' stage.bundle.js
} > humanoit.js
node --check humanoit.js
cp humanoit.js "$assets/humanoit.js"
if [[ ${1:-} == --tools ]]; then
    # The GLB writer + reader are for offline authoring only.
    # Keep motion/external.js unchanged. The T-pose correction branch imports
    # the publisher's entire fitted body at module initialization. Reject this
    # branch explicitly. Mio starts with lowered arms and uses its own bind pose.
    cat > humanoit/src/posing/index.js <<'EOF'
export function createPoser() {
    throw Error("T-pose correction needs the separate publisher-approved body package");
}
EOF
    bun build export.js --minify --target browser --format iife --outfile tools.js
    node --check tools.js
    cp tools.js "$cache/tools.js"
    bun build sculpt-io.js --minify --target browser --format iife --outfile sculpt-io.bundle.js
    node --check sculpt-io.bundle.js
    cp sculpt-io.bundle.js "$cache/sculpt-io.js"
fi
if [[ ${1:-} == --viewer ]]; then
    "$root/scripts/mio-avatar" --avatar-viewer "${@:2}"
fi
