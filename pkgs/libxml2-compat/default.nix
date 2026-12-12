{ lib, stdenv, fetchurl, zlib }:

# x86sim's UBI 9 Swift lldb links libxml2 with soname 2. nixpkgs moved to
# libxml2 2.15 (soname 16), so keep the older ABI beside it for the toolchain.
stdenv.mkDerivation {
  pname = "libxml2";
  version = "2.13.5";

  src = fetchurl {
    url = "https://download.gnome.org/sources/libxml2/2.13/libxml2-2.13.5.tar.xz";
    hash = "sha256-dPwWMhejlkJX0745r5Q+CIYSY8QjH571tJa29tTHsrY=";
  };

  configureFlags = [
    "--disable-static"
    "--without-python"
  ];

  buildInputs = [ zlib ];

  meta = with lib; {
    description = "XML C parser and toolkit, kept at the soname 2 ABI";
    homepage = "https://gitlab.gnome.org/GNOME/libxml2";
    license = licenses.mit;
    platforms = platforms.linux;
  };
}
