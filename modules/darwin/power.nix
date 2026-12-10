{ lib, ... }:
{
  # A closed MacBook with disablesleep is a thermal risk, so lid-closed
  # operation is explicit. Idle sleep stays off; the lid can still sleep it.
  options.mac.power.disableSleep = lib.mkOption {
    type = lib.types.bool;
    default = false;
    description = "Keep a MacBook awake with the lid closed. Use only with power and ventilation.";
  };
}
