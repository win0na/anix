{
  description = "anix host configuration";

  inputs.anix.url = "github:win0na/anix";

  outputs = { self, anix }:
    anix.lib.mkHostFlake {
      host = "example";
      modules = [ ./hosts/example.nix ];
    };
}
