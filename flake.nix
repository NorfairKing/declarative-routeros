{
  description = "declarative-routeros";
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs?ref=nixos-26.05";
    pre-commit-hooks.url = "github:cachix/pre-commit-hooks.nix";
    hopinion.url = "github:NorfairKing/hopinion";
    hopinion.flake = false;
  };

  outputs =
    { self
    , nixpkgs
    , pre-commit-hooks
    , hopinion
    }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs {
        inherit system;
        config.allowUnfree = true;
        overlays = [
          self.overlays.${system}
        ];
      };

      # A nixpkgs of its own, because its overlay overrides haskellPackages and
      # nothing it does should change what gets built.
      hopinionPkgs = import nixpkgs {
        inherit system;
        overlays = [
          self.overlays.${system}
          (import (hopinion + "/nix/overlay.nix"))
        ];
      };
    in
    {
      overlays.${system} = import ./nix/overlay.nix;
      packages.${system} = {
        default = pkgs.declarative-routeros;

        inherit (pkgs.declarative-routeros) routeros-check;
        routeros-vmtest-selftest = pkgs.declarative-routeros.vmtestSelftest;
      };

      checks.${system} = {
        release = self.packages.${system}.default;
        shell = self.devShells.${system}.default;

        inherit (pkgs.declarative-routeros) routeros-check;

        routeros-deploy-selftest = pkgs.declarative-routeros.deploySelftest;

        # Which RouterOS a vm test boots, decided from the record alone, so this
        # needs no image and no vm.
        chr-for-chassis =
          let
            inherit (pkgs.declarative-routeros) chrs;
            recorded = {
              version = "7.21";
              chr = {
                url = "https://download.mikrotik.com/routeros/7.21/chr-7.21-arm64.img.zip";
                sha256 = "7a76d2ea13cea87a63842b9401657e51c886fb7aef452a29d2d231e0d4d57a17";
              };
            };
            unrecorded = { version = "7.11beta4"; chr = null; };
            downloadedBeforeRecordsNamedOne = { version = "7.11beta4"; };
            versionFor = described: (chrs.forChassis described).version;
          in
          assert versionFor recorded == "7.21";
          assert versionFor unrecorded == chrs.default.version;
          assert versionFor downloadedBeforeRecordsNamedOne == chrs.default.version;
          pkgs.runCommand "chr-for-chassis" { } "touch $out";

        hopinion = hopinionPkgs.hopinion.makeHopinionCheck {
          src = ./.;
          packages = [ "routeros-check" ];
        };

        pre-commit = pre-commit-hooks.lib.${system}.run {
          src = ./.;
          hooks = {
            nixpkgs-fmt.enable = true;
            hpack.enable = true;
            ormolu.enable = true;
            deadnix.enable = true;
            statix.enable = true;
            # The dangerous functions list is vendored in ./.hlint.yaml, since
            # hlint cannot fetch one.
            hlint.enable = true;
          };
        };
      };
      devShells.${system}.default = pkgs.mkShell {
        name = "declarative-routeros-shell";
        buildInputs = with pkgs; [
          cargo
          clippy
          openssl
          pkg-config
          rust-analyzer
          rustfmt
          rustc
        ] ++ self.checks.${system}.pre-commit.enabledPackages;
        inherit (self.checks.${system}.pre-commit) shellHook;
      };
    };
}
