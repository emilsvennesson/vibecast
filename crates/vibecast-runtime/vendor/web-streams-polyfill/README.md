Bundled [web-streams-polyfill](https://github.com/MattiasBuelens/web-streams-polyfill)
4.5.1 (MIT) for QuickJS in the receiver window and workers. No npm dependency
at build time or runtime. To reproduce, run in this directory

```sh
npm pack --ignore-scripts web-streams-polyfill@4.5.1
openssl dgst -sha512 -binary web-streams-polyfill-4.5.1.tgz | openssl base64 -A
# pFmV/G8K9uKW3I3xx3vqpKYLBer7K1wZej5uU66zhtjzG1bfE6e+OHNxhmGb9UsXe+geX4/lndxJDgs7wbYO9g==
tar -xOf web-streams-polyfill-4.5.1.tgz package/dist/polyfill.js > polyfill.js
tar -xOf web-streams-polyfill-4.5.1.tgz package/LICENSE > LICENSE
rm web-streams-polyfill-4.5.1.tgz
```
