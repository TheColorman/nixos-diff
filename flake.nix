{
  description = "Compare NixOS system closures and nixpkgs release notes";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-parts = {
      url = "github:hercules-ci/flake-parts";
      inputs.nixpkgs-lib.follows = "nixpkgs";
    };
    pkgs-by-name-for-flake-parts.url = "github:drupol/pkgs-by-name-for-flake-parts";
  };

  outputs =
    inputs:
    inputs.flake-parts.lib.mkFlake { inherit inputs; } {
      imports = [ inputs.pkgs-by-name-for-flake-parts.flakeModule ];

      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];

      perSystem =
        { pkgs, self', ... }:
        {
          pkgsDirectory = ./pkgs;
          packages.default = self'.packages.nixos-diff;

          devShells.default = pkgs.mkShell {
            env.AWS_LC_SYS_USE_SYSTEM = "1";
            packages = with pkgs; [
              aws-lc
              cargo
              clippy
              dix
              nixfmt
              pkg-config
              rust-analyzer
              rustc
              rustfmt
            ];
          };
        };
    };
}
