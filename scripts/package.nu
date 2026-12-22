#!/usr/bin/env nu

const root = path self ..

def host_target [] {
    rustc -vV | lines | where ($it | str starts-with "host:") | first | str replace "host:" "" | str trim
}

def sha256_hex [file: string] {
    open --raw $file | hash sha256
}

def main [
    --target: string        # Rust target triple (defaults to host target).
    --out-dir: string = "dist"  # Output directory for tarballs and SHA256SUMS.
    --skip-smoke            # Skip executing smoke tests on extracted binary.
] {
    cd $root
    let manifest = (open Cargo.toml)
    let version = $manifest.package.version
    let triple = if $target != null { $target } else { host_target }
    let pkg_stem = $"nui-carbon-v($version)-($triple)"
    let archive_name = $"($pkg_stem).tar.gz"

    print -e $"==> Building release binary for ($triple)"
    cargo build --release --locked --target $triple

    mkdir $out_dir
    let stage_root = ($out_dir | path join ".stage")
    if ($stage_root | path exists) {
        rm -rf $stage_root
    }
    let stage_pkg = ($stage_root | path join $pkg_stem)
    mkdir $stage_pkg

    let built_bin = (["target" $triple "release" "nui-carbon"] | path join)
    cp $built_bin ($stage_pkg | path join "nui-carbon")
    cp README.md ($stage_pkg | path join "README.md")
    cp LICENSE ($stage_pkg | path join "LICENSE")
    chmod +x ($stage_pkg | path join "nui-carbon")

    let archive_path = ($out_dir | path join $archive_name)
    ^tar -C $stage_root -czf $archive_path $pkg_stem
    rm -rf $stage_root

    if not $skip_smoke {
        print -e $"==> Smoke-testing extracted tarball ($archive_name)"
        let smoke_dir = ($out_dir | path join ".smoke")
        if ($smoke_dir | path exists) {
            rm -rf $smoke_dir
        }
        mkdir $smoke_dir
        ^tar -C $smoke_dir -xzf $archive_path
        let smoke_bin = ($smoke_dir | path join $pkg_stem "nui-carbon")
        let ver_out = (^$smoke_bin --version | str trim)
        if not ($ver_out | str contains $version) {
            error make --unspanned { msg: $"smoke test version mismatch: ($ver_out)" }
        }
        let _ = (^$smoke_bin skill)
        let _ = (^$smoke_bin pi-extension)
        let _ = (^$smoke_bin --config ($smoke_dir | path join "cfg") config show)
        let _ = (^$smoke_bin --state ($smoke_dir | path join "st.kdl") list)
        rm -rf $smoke_dir
    }

    let tarballs = (glob $"($out_dir)/nui-carbon-v*.tar.gz" | sort)
    let sums = ($tarballs | each {|f|
        let digest = (sha256_hex $f)
        let fname = ($f | path basename)
        $"($digest)  ($fname)"
    } | str join "
") + "
"
    let sums_path = ($out_dir | path join "SHA256SUMS")
    $sums | save --force $sums_path

    print {
        archive: $archive_path
        sha256sums: $sums_path
    }
}
