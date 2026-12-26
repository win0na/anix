# The aarch64-linux userland an iOS host runs. The template only marks the
# host; add the packages the anix runtime needs here.
{ ... }:
{
  anix.template.markers = [ "ios-userland" ];
}
