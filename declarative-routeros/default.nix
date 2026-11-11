{ lib
, rustPlatform
, pkg-config
, openssl
, makeWrapper
, curl
}:
rustPlatform.buildRustPackage {
  pname = "declarative-routeros";
  version = "0.0.0";

  src = ./.;

  nativeBuildInputs = [
    pkg-config
    makeWrapper
  ];

  buildInputs = [ openssl ];

  cargoLock = {
    lockFile = ./Cargo.lock;
  };

  # `download` asks MikroTik for the checksum of the image a vm test boots.
  postInstall = ''
    wrapProgram $out/bin/declarative-routeros --prefix PATH : ${lib.makeBinPath [ curl ]}
  '';

  meta.mainProgram = "declarative-routeros";
}
