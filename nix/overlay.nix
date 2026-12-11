final: prev: {
  # In the package set rather than beside it, because what the compiler wrote
  # down about this package is only reachable from the set that built it.
  haskellPackages = prev.haskellPackages.override (old: {
    overrides = final.lib.composeExtensions (old.overrides or (_: _: { }))
      (hself: hsuper: {
        # Marked broken in nixpkgs; only its bounds are stale.
        diagnose = final.haskell.lib.compose.markUnbroken
          (final.haskell.lib.compose.doJailbreak hsuper.diagnose);

        routeros-check = hself.callCabal2nix "routeros-check" ../routeros-check { };
      });
  });

  declarative-routeros =
    let
      tool = final.callPackage ../declarative-routeros { };
      chrs = final.callPackage ./chr.nix { };
      routeros-check = final.callPackage ../routeros-check { };
      # The vm tests hand the router its configuration over this libslirp's
      # tftp server.
      # Patched here rather than in the whole package set, so only the qemu
      # that boots routers is rebuilt.
      # Since libslirp 4.9.6 its tftp server agrees to block sizes larger than
      # a packet and then cuts the transfer short, so the router imports half
      # its configuration.
      # The bug came with libslirp commit c224db01 ("tftp: Drop
      # TFTP_BLOCKSIZE_MAX"); remove the patch once libslirp fixes it.
      libslirp = prev.libslirp.overrideAttrs (old: {
        patches = (old.patches or [ ]) ++ [ ./libslirp-tftp-blksize.patch ];
      });
      qemu = final.qemu.override {
        inherit libslirp;
        # Only the routers' architecture, to keep the rebuild short, plus the
        # host's, which nixpkgs links qemu-kvm to.
        hostCpuTargets = [ "aarch64-softmmu" "x86_64-softmmu" ];
      };
      vmtestFor = final.callPackage ./vmtest-for.nix { inherit chrs qemu; };
      vmtestCheckFor = final.callPackage ./vmtest-check-for.nix {
        routeros-vmtest-for = vmtestFor;
      };
      vmtestRefusalFor = final.callPackage ./vmtest-refusal-for.nix {
        routeros-vmtest-for = vmtestFor;
      };
      checkedFor = final.callPackage ./checked-for.nix { inherit routeros-check; };
      deploytestFor = final.callPackage ./deploytest-for.nix {
        declarative-routeros = tool;
        routeros-vmtest-for = vmtestFor;
      };
      deployFor = final.callPackage ./deploy-for.nix {
        declarative-routeros = tool;
        inherit routeros-check;
        routeros-checked-for = checkedFor;
        routeros-vmtest-check-for = vmtestCheckFor;
        routeros-deploytest-for = deploytestFor;
      };
    in
    tool.overrideAttrs (old: {
      passthru = (old.passthru or { }) // {
        chr = chrs.default;
        inherit chrs routeros-check checkedFor vmtestFor vmtestCheckFor vmtestRefusalFor deploytestFor deployFor;

        deploySelftest = final.callPackage ./deploy-selftest.nix {
          routeros-deploy-for = deployFor;
        };

        deploytestSelftest = final.callPackage ./deploytest-selftest.nix {
          routeros-deploy-for = deployFor;
        };

        deadmanTest = final.callPackage ./deadman-test.nix {
          declarative-routeros = tool;
          routeros-deploy-for = deployFor;
          routeros-vmtest-for = vmtestFor;
        };

        vmtestSelftest = final.callPackage ./vmtest-selftest.nix {
          declarative-routeros = tool;
          routeros-vmtest-for = vmtestFor;
          routeros-vmtest-check-for = vmtestCheckFor;
          routeros-vmtest-refusal-for = vmtestRefusalFor;
          routeros-checked-for = checkedFor;
        };
      };
    });
}
