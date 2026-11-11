{ lib
, fetchurl
, runCommand
, unzip
}:
# MikroTik's Cloud Hosted Router: the only build of RouterOS that boots under
# qemu. Unlicensed it runs at 1Mbit per interface, plenty to import a file.
let
  imageOf = { version, url, sha256 }:
    let
      name = lib.removeSuffix ".zip" (baseNameOf url);
    in
    runCommand name
      {
        nativeBuildInputs = [ unzip ];
        passthru = {
          inherit version;
          architecture = "arm64";
        };
      } ''
      unzip ${fetchurl { inherit url sha256; }}
      mv ${name} $out
    '';

  # For a router whose own RouterOS has no image, or whose record was
  # downloaded before records named one.
  default = imageOf {
    version = "7.25.1";
    url = "https://download.mikrotik.com/routeros/7.25.1/chr-7.25.1-arm64.img.zip";
    sha256 = "205e8408c61eeb0da7554e81b7ec508294b54b6d1a66d7e90fa57cd3f123a77e";
  };
in
{
  inherit default;

  # The router's own RouterOS, when `declarative-routeros download` found an
  # image of it: a vm running another version compiles some files differently.
  forChassis = described:
    if described.chr or null != null
    then imageOf { inherit (described) version; inherit (described.chr) url sha256; }
    else default;
}
