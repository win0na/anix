{ userName, ... }:

{
  home.homeDirectory = "/home/${userName}";
  home.stateVersion = "26.11";

  xdg.configFile."hypr/hyprland.conf".source = ./hypr/hyprland.conf;
}
