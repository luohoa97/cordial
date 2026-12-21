A throwaway three-certificate chain (root, "Developer ID CA", "Developer ID
Application" for team `TESTTEAM01`) and a CMS signature over `cd.bin`, made with
`openssl` and used by `../tests.rs`. The keys were discarded. Nothing here is
Roblox's or Apple's; the real signature is checked only by an ignored test that
needs the Player on disk.
