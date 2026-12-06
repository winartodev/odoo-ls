from odoo import models


class ConfigParamDepUser(models.Model):
    _name = 'config.param.dep.user'
    _description = 'Config parameter users in a dependent module'

    def use_params(self):
        icp = self.env['ir.config_parameter'].sudo()
        return icp.get_param('cp.')
