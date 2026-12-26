# A graphical desktop. The template only marks the host; add the display
# manager, audio, and desktop packages your machine needs.
{ ... }:
{
  anix.template.markers = [ "desktop" ];
}
