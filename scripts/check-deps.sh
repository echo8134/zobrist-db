#!/usr/bin/env bash
# Resolve the full graph so two copies of Core cannot hide behind the same version.
set -euo pipefail
cd "$(dirname "$0")/.."

cargo metadata --locked --format-version 1 --all-features | jq -e '
  .workspace_root as $root
  | [.packages[] | select(.name | startswith("zobrist-"))] as $libraries
  | if ($libraries | map(.id) | sort) != (.workspace_members | sort)
      or ($libraries | map(.name) | sort) != ["zobrist-core", "zobrist-store"]
    then error("Expected one workspace Core and Store. Check package sources: \($libraries | map(.id))")
    else . end
  | ($libraries[] | select(.name == "zobrist-core")) as $core
  | ($libraries[] | select(.name == "zobrist-store")) as $store
  | if $core.manifest_path != ($root + "/crates/core/Cargo.toml")
      or $store.manifest_path != ($root + "/crates/store/Cargo.toml")
      or (any($store.dependencies[]; .name == "zobrist-core" and .kind == null
            and .path == ($root + "/crates/core")) | not)
    then error("Store must depend directly on the local crates/core package")
    else . end
  | $libraries[]
  | .name as $crate
  | .dependencies[]
  | select(.kind != "dev")
  | if $crate == "zobrist-core" then
      if .name == "shakmaty" or .name == "pgn-reader" then true
      else error("Core may not depend on \(.name). Keep file and platform code outside Core.") end
    elif (.name | test("^(reqwest$|rusqlite$|tauri(-|$)|shakmaty(-|$)|pgn-reader$)")) then
      error("Store may not depend on \(.name). Use Core for chess rules and PGN.")
    else true end
' > /dev/null
