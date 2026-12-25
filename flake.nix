{
  description = "Desktop Scratchpad: a temporary spatial file workspace";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs =
    {
      self,
      nixpkgs,
      flake-utils,
    }:
    flake-utils.lib.eachSystem [ "x86_64-linux" "aarch64-linux" ] (
      system:
      let
        pkgs = import nixpkgs { inherit system; };
        inherit (pkgs) lib;

        gsettingsSchemaDir =
          "${pkgs.gsettings-desktop-schemas}/share/gsettings-schemas/${pkgs.gsettings-desktop-schemas.name}/glib-2.0/schemas";
        gtkSchemaDir =
          "${pkgs.gtk4}/share/gsettings-schemas/${pkgs.gtk4.name}/glib-2.0/schemas";

        shellDataEnv = ''
          export GSETTINGS_SCHEMA_DIR="${gsettingsSchemaDir}:${gtkSchemaDir}"
          export XDG_DATA_DIRS="${pkgs.adwaita-icon-theme}/share:${pkgs.gsettings-desktop-schemas}/share''${XDG_DATA_DIRS:+:$XDG_DATA_DIRS}"
          export LD_LIBRARY_PATH="${lib.makeLibraryPath (with pkgs; [ gtk4 libadwaita glib ])}''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
        '';

        desktop-scratchpad = pkgs.rustPlatform.buildRustPackage {
          pname = "desktop-scratchpad";
          version = "0.1.0";
          src = lib.cleanSource ./.;
          cargoLock.lockFile = ./Cargo.lock;

          nativeBuildInputs = with pkgs; [
            pkg-config
            wrapGAppsHook4
          ];

          buildInputs = with pkgs; [
            gtk4
            libadwaita
            glib
            gsettings-desktop-schemas
            adwaita-icon-theme
            xz
            bzip2
            zstd
          ];

          nativeCheckInputs = with pkgs; [
            xvfb-run
            xauth
          ];

          doCheck = true;

          checkPhase = ''
            ${shellDataEnv}
            export HOME="$(mktemp -d)"
            export GDK_BACKEND=x11
            export GTK_USE_PORTAL=0
            export NO_AT_BRIDGE=1
            export GSETTINGS_BACKEND=memory
            export XDG_RUNTIME_DIR="$(mktemp -d)"
            cargo test --release --offline --lib --target ${pkgs.stdenv.hostPlatform.config}
            xvfb-run -a cargo test --release --offline --test gui_smoke --target ${pkgs.stdenv.hostPlatform.config} -- --test-threads=1
            runHook postCheck
          '';

          meta = with lib; {
            description = "A temporary spatial file workspace";
            mainProgram = "desktop-scratchpad";
            license = licenses.gpl3Plus;
            platforms = platforms.linux;
          };
        };
      in
      {
        packages = {
          inherit desktop-scratchpad;
          default = desktop-scratchpad;
        };

        apps.default = {
          type = "app";
          program = "${desktop-scratchpad}/bin/desktop-scratchpad";
        };

        checks.default = desktop-scratchpad;

        devShells.default = pkgs.mkShell {
          nativeBuildInputs = with pkgs; [
            cargo
            rustc
            rustfmt
            clippy
            rust-analyzer
            pkg-config
            wrapGAppsHook4
            xvfb-run
            xauth
          ];

          buildInputs = with pkgs; [
            gtk4
            libadwaita
            glib
            gsettings-desktop-schemas
            adwaita-icon-theme
            xz
            bzip2
            zstd
          ];

          RUST_SRC_PATH = pkgs.rustPlatform.rustLibSrc;

          shellHook = shellDataEnv;
        };
      }
    );
}
