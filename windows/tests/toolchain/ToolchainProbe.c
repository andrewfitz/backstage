__declspec(dllexport) unsigned long backstage_toolchain_probe(void)
{
    return (unsigned long)sizeof(void *);
}
