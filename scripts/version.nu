#!/usr/bin/env nu

const root = path self ..

def main [
    --bump: string  # Bump kind: patch, minor, or major.
    --set: string   # Explicit semantic version X.Y.Z.
    --apply         # Write updated version to Cargo.toml and Cargo.lock (observe by default).
] {
    cd $root
    let manifest = (open Cargo.toml)
    let current = $manifest.package.version

    if $bump == null and $set == null {
        print {
            name: $manifest.package.name
            version: $current
            tag: $"nui-carbon-($current)"
        }
        return
    }

    let parts = ($current | split row "." | each { into int })
    if ($parts | length) != 3 {
        error make --unspanned { msg: $"current version is not X.Y.Z: ($current)" }
    }

    let next = if $set != null {
        let check = ($set | parse --regex '^(?<maj>d+).(?<min>d+).(?<pat>d+)$')
        if ($check | is-empty) {
            error make --unspanned { msg: $"invalid semantic version: ($set)" }
        }
        $set
    } else {
        match $bump {
            "major" => $"($parts.0 + 1).0.0"
            "minor" => $"($parts.0).($parts.1 + 1).0"
            "patch" => $"($parts.0).($parts.1).($parts.2 + 1)"
            _ => { error make --unspanned { msg: $"--bump must be major, minor, or patch (got ($bump))" } }
        }
    }

    if not $apply {
        print {
            observed_only: true
            from: $current
            to: $next
            next_tag: $"nui-carbon-($next)"
        }
        return
    }

    let raw = (open Cargo.toml --raw)
    let updated = ($raw | str replace $"version = "($current)"" $"version = "($next)"")
    $updated | save --force Cargo.toml
    cargo generate-lockfile
    print {
        applied: true
        from: $current
        to: $next
        tag: $"nui-carbon-($next)"
    }
}
