{
    'name': 'Manifest Support Diag',
    'version': '1.0',
    'depends': [],
    'auto_install': ['module_manifest_support_nope'],  # OLS04022
    'pre_init_hook': 'missing_hook',  # OLS04021
    'post_init_hook': 'present_hook',
    'uninstall_hook': '',
    'post_load': 'imported_hook',
    'installable': True,
}
