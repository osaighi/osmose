# osmose-ai test data

**Test-only keys, of no value.** `test_rsa_key.pem` and `other_rsa_key.pem` are 2048-bit RSA
keys generated for the unit tests in `src/chatgpt/tests.rs`. They sign fake identity tokens,
checked by a fake local authorization server (wiremock). They protect nothing, are not secrets,
match no real service and must never be used anywhere else.

To regenerate them:

```sh
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out test_rsa_key.pem
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out other_rsa_key.pem
```
