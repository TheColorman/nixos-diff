{
  lib,
  rustPlatform,
  aws-lc,
  makeWrapper,
  pkg-config,
  dix,
}:

rustPlatform.buildRustPackage {
  pname = "nixos-diff";
  version = (lib.importTOML ../../Cargo.toml).package.version;

  src = lib.fileset.toSource {
    root = ../..;
    fileset = lib.fileset.unions [
      ../../Cargo.toml
      ../../Cargo.lock
      ../../src
    ];
  };

  cargoLock.lockFile = ../../Cargo.lock;
  nativeBuildInputs = [
    makeWrapper
    pkg-config
  ];
  buildInputs = [ aws-lc ];

  postInstall = ''
    wrapProgram "$out/bin/nixos-diff" --prefix PATH : ${lib.makeBinPath [ dix ]}
  '';

  meta = {
    description = "Compare NixOS system closures and nixpkgs release notes";
    mainProgram = "nixos-diff";
    platforms = lib.platforms.linux;
  };
}
