{ lib, stdenv, fetchurl, zlib, openssl, libffi, ncurses, readline, sqlite, bzip2, xz }:

# x86sim's UBI 9 Swift lldb links libpython3.9.so.1.0. nixpkgs no longer
# carries Python 3.9, and the soname has to match for the embedded
# interpreter, so build just enough of 3.9 to provide the shared library.
stdenv.mkDerivation {
  pname = "python";
  version = "3.9.23";

  src = fetchurl {
    url = "https://www.python.org/ftp/python/3.9.23/Python-3.9.23.tgz";
    hash = "sha256-mmmq0YTcHQb2gZkwdB2joyjTSHWkH4ujOHV3Tb/FG1E=";
  };

  configureFlags = [
    "--enable-shared"
    "--with-ensurepip=no"
  ];

  buildInputs = [
    zlib
    openssl
    libffi
    ncurses
    readline
    sqlite
    bzip2
    xz
  ];

  doCheck = false;

  meta = with lib; {
    description = "Python 3.9 shared library for the UBI 9 Swift lldb";
    homepage = "https://www.python.org";
    license = licenses.psfl;
    platforms = platforms.linux;
  };
}
