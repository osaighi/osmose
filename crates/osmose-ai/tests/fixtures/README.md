# Données de test d'osmose-ai

**Clés de test uniquement, sans valeur.** `test_rsa_key.pem` et `other_rsa_key.pem` sont des clés
RSA 2048 bits générées pour les tests unitaires de `src/chatgpt/tests.rs`. Elles signent des jetons
d'identité factices, vérifiés par un faux serveur d'autorisation local (wiremock). Elles ne
protègent rien, ne correspondent à aucun service réel et ne doivent jamais servir ailleurs.

*Test-only keys: these RSA keys were generated for unit tests, protect nothing and are not secrets.*

Pour les régénérer :

```sh
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out test_rsa_key.pem
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out other_rsa_key.pem
```
